import {clamp} from 'es-toolkit/math';
import {isFinitePositive} from '@contracts/runtimeGuards';
import type {TPdfViewRotation} from '@contracts/shared';
import type {IPdfPageMetric} from '@app/types/pdfUi';
import {
    createLazyIndexedCollection,
    isLazyIndexedCollection,
    type ILazyIndexedCollection,
} from '@app/modules/document-viewer/virtualization/pageVirtualization';

type IPdfLazyIndexedCollection<T> = ILazyIndexedCollection<T>;
export type {IPdfLazyIndexedCollection};

/**
 * A page metric collection is deliberately small at the interface. Callers
 * can still use `length`, numeric reads, and `map`, while large documents keep
 * their values in bounded chunks instead of allocating one array per page.
 */
export interface IPdfPageMetricCollection extends ILazyIndexedCollection<IPdfPageMetric> {
    readonly isSparsePageMetricCollection: true;
    readonly exactPageCount: number;
    readonly estimate: (index: number) => IPdfPageMetric;
    readonly estimateRange: (start: number, end: number, dimension: 'width' | 'height') => number;
    readonly maximumWidth: number;
    readonly maximumHeight: number;
    readonly knownIndices: readonly number[];
    readonly hasExact: (index: number) => boolean;
}

export const PDF_PAGE_METRICS_CHUNK_SIZE = 256;
// Keep the established dense behavior for ordinary documents. Above this
// boundary, page metrics remain sparse so a page arrival cannot rebuild a
// page-count-sized layout graph in the renderer.
export const PDF_PAGE_METRICS_DENSE_LIMIT = 20_000;
export const PAGE_WIDTH_EQUALIZATION_MAX_FACTOR = 8;
export const PAGE_WIDTH_EQUALIZATION_MIN_FACTOR = 1 / PAGE_WIDTH_EQUALIZATION_MAX_FACTOR;

const EXPLICIT_SPARSE_PAGE_METRICS = Symbol('explicitSparsePageMetrics');

/**
 * Marks a raw page-metrics array as explicitly sparse so normalization and
 * layout stay on the sparse path even when `totalPages <= PDF_PAGE_METRICS_DENSE_LIMIT`
 * (for example, low-tier PDF.js fallback opens above the low-tier eager cutoff).
 */
export function markSparsePageMetrics<T extends IPdfPageMetric[]>(pageMetrics: T): T {
    if (!isExplicitSparsePageMetrics(pageMetrics)) {
        Object.defineProperty(pageMetrics, EXPLICIT_SPARSE_PAGE_METRICS, {
            configurable: true,
            enumerable: false,
            value: true,
        });
    }
    return pageMetrics;
}

export function isExplicitSparsePageMetrics(value: unknown): boolean {
    if (isSparsePageMetricCollection(value)) {
        return true;
    }
    return (
        typeof value === 'object' &&
        value !== null &&
        EXPLICIT_SPARSE_PAGE_METRICS in value &&
        (value as Record<PropertyKey, unknown>)[EXPLICIT_SPARSE_PAGE_METRICS] === true
    );
}

interface IKnownMetricEntry {
    index: number;
    metric: IPdfPageMetric;
}

function isValidPageMetric(metric: IPdfPageMetric | null | undefined): metric is IPdfPageMetric {
    return isFinitePositive(metric?.width) && isFinitePositive(metric.height);
}

function clonePageMetric(metric: IPdfPageMetric): IPdfPageMetric {
    return {
        width: metric.width,
        height: metric.height,
        ...(metric.rotation !== undefined ? {rotation: metric.rotation} : {}),
        ...(metric.userUnit !== undefined ? {userUnit: metric.userUnit} : {}),
        ...(metric.viewScale !== undefined ? {viewScale: metric.viewScale} : {}),
    };
}

export function equalizePageMetricToReferenceWidth(metric: IPdfPageMetric, referenceWidth: number): IPdfPageMetric {
    if (!isFinitePositive(referenceWidth) || !isFinitePositive(metric.width)) {
        return clonePageMetric(metric);
    }
    const viewScale = clamp(referenceWidth / metric.width, PAGE_WIDTH_EQUALIZATION_MIN_FACTOR, PAGE_WIDTH_EQUALIZATION_MAX_FACTOR);
    return {
        ...clonePageMetric(metric),
        width: metric.width * viewScale,
        height: metric.height * viewScale,
        viewScale,
    };
}

/**
 * Picks the lower median of known projected page widths so normal document
 * pages keep `viewScale === 1` while oversized scans shrink to match them
 * instead of hijacking the whole document's zoom scale.
 */
function resolveEqualizationReferenceWidth(knownWidths: readonly number[], fallbackWidth: number | null) {
    if (knownWidths.length > 0) {
        const sorted = knownWidths.toSorted((left, right) => left - right);
        return sorted[Math.floor((sorted.length - 1) / 2)] ?? 0;
    }
    return fallbackWidth !== null && isFinitePositive(fallbackWidth) ? fallbackWidth : 0;
}

/**
 * Layout owns the document's projected dimensions. It never changes the
 * source metric, which keeps PDF persistence, print, and source-space tools
 * independent from a display rotation.
 */
export function projectPdfPageMetricForView(metric: IPdfPageMetric, viewRotation: TPdfViewRotation = 0): IPdfPageMetric {
    const cloned = clonePageMetric(metric);
    if (viewRotation === 90 || viewRotation === 270) {
        return {
            ...cloned,
            width: cloned.height,
            height: cloned.width,
        };
    }
    return cloned;
}

export function getIndexedValue<T>(values: readonly T[] | ILazyIndexedCollection<T>, index: number) {
    if (isLazyIndexedCollection<T>(values)) {
        return values.get(index);
    }
    return values[index];
}

function collectKnownMetricEntries(
    pageMetrics: readonly IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>,
    totalPages: number,
): IKnownMetricEntry[] {
    if (isLazyIndexedCollection<IPdfPageMetric>(pageMetrics)) {
        const collection = pageMetrics as Partial<IPdfPageMetricCollection>;
        if (collection.knownIndices) {
            return collection.knownIndices
                .map((index) => {
                    const metric = getIndexedValue(pageMetrics, index);
                    return isValidPageMetric(metric)
                        ? {
                              index,
                              metric,
                          }
                        : null;
                })
                .filter((entry): entry is IKnownMetricEntry => entry !== null);
        }
    }

    // Object.keys walks only materialized sparse entries. That matters for a
    // pageMetrics array whose length is one million but which has a handful of
    // measured pages. Dense ordinary documents stay on the simpler path.
    const entries: IKnownMetricEntry[] = [];
    for (const key of Object.keys(pageMetrics)) {
        if (!/^\d+$/.test(key)) {
            continue;
        }
        const index = Number(key);
        if (!Number.isSafeInteger(index) || index < 0 || index >= totalPages) {
            continue;
        }
        const metric = getIndexedValue(pageMetrics, index);
        if (isValidPageMetric(metric)) {
            entries.push({
                index,
                metric,
            });
        }
    }
    entries.sort((left, right) => left.index - right.index);
    return entries;
}

function resolveNearestMetricEntryIndex(entries: readonly IKnownMetricEntry[], targetIndex: number) {
    if (entries.length === 0) {
        return -1;
    }

    let low = 0;
    let high = entries.length;
    while (low < high) {
        const middle = low + Math.floor((high - low) / 2);
        const entry = entries[middle];
        if (!entry) {
            high = middle;
            continue;
        }
        if (entry.index <= targetIndex) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }

    const after = entries[low] ?? null;
    const before = entries[low - 1] ?? null;
    if (before && after) {
        const beforeDistance = targetIndex - before.index;
        const afterDistance = after.index - targetIndex;
        return beforeDistance <= afterDistance ? low - 1 : low;
    }
    return before ? low - 1 : low;
}

function createSparsePageMetrics(options: {
    pageMetrics: readonly IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>;
    totalPages: number;
    fallbackMetric: IPdfPageMetric;
    hasExplicitFallbackWidth: boolean;
    entries: readonly IKnownMetricEntry[];
    viewRotation: TPdfViewRotation;
    equalizeWidths: boolean;
}): IPdfPageMetricCollection {
    const rotationProjectedEntries = options.entries.map((entry) => ({
        index: entry.index,
        metric: projectPdfPageMetricForView(entry.metric, options.viewRotation),
    }));
    let fallbackMetric = options.fallbackMetric;
    let projectedEntries = rotationProjectedEntries;
    if (options.equalizeWidths) {
        const referenceWidth = resolveEqualizationReferenceWidth(
            rotationProjectedEntries.map((entry) => entry.metric.width),
            options.hasExplicitFallbackWidth ? options.fallbackMetric.width : null,
        );
        if (isFinitePositive(referenceWidth)) {
            fallbackMetric = equalizePageMetricToReferenceWidth(options.fallbackMetric, referenceWidth);
            projectedEntries = rotationProjectedEntries.map((entry) => ({
                index: entry.index,
                metric: equalizePageMetricToReferenceWidth(entry.metric, referenceWidth),
            }));
        }
    }
    const projectedByIndex = new Map<number, IPdfPageMetric>(projectedEntries.map((entry) => [entry.index, entry.metric]));
    let maximumWidth = fallbackMetric.width;
    let maximumHeight = fallbackMetric.height;
    const estimatedWidthPrefixes = [0];
    const estimatedHeightPrefixes = [0];
    let segmentStart = 0;
    for (const [index, entry] of projectedEntries.entries()) {
        maximumWidth = Math.max(maximumWidth, entry.metric.width);
        maximumHeight = Math.max(maximumHeight, entry.metric.height);
        const nextEntry = projectedEntries[index + 1];
        const segmentEnd = nextEntry ? Math.floor((entry.index + nextEntry.index) / 2) + 1 : options.totalPages;
        const length = segmentEnd - segmentStart;
        estimatedWidthPrefixes.push(estimatedWidthPrefixes[index]! + length * entry.metric.width);
        estimatedHeightPrefixes.push(estimatedHeightPrefixes[index]! + length * entry.metric.height);
        segmentStart = segmentEnd;
    }

    const estimate = (index: number) => projectedEntries[resolveNearestMetricEntryIndex(projectedEntries, index)]?.metric ?? fallbackMetric;
    const estimatePrefix = (end: number, dimension: 'width' | 'height') => {
        const index = resolveNearestMetricEntryIndex(projectedEntries, end - 1);
        const entry = projectedEntries[index];
        if (!entry) {
            return end * fallbackMetric[dimension];
        }
        const previous = projectedEntries[index - 1];
        const start = previous ? Math.floor((previous.index + entry.index) / 2) + 1 : 0;
        const prefixes = dimension === 'width' ? estimatedWidthPrefixes : estimatedHeightPrefixes;
        return prefixes[index]! + (end - start) * entry.metric[dimension];
    };
    const estimateRange = (start: number, end: number, dimension: 'width' | 'height') => {
        const boundedStart = Math.max(0, Math.min(options.totalPages, Math.trunc(start)));
        const boundedEnd = Math.max(boundedStart, Math.min(options.totalPages, Math.trunc(end)));
        return estimatePrefix(boundedEnd, dimension) - estimatePrefix(boundedStart, dimension);
    };
    const collection = createLazyIndexedCollection<IPdfPageMetric>({
        length: options.totalPages,
        getValue: (index) => {
            const exactMetric = projectedByIndex.get(index);
            if (exactMetric) {
                return clonePageMetric(exactMetric);
            }
            return clonePageMetric(estimate(index));
        },
    }) as IPdfPageMetricCollection;

    Object.defineProperties(collection, {
        isSparsePageMetricCollection: {
            configurable: false,
            enumerable: false,
            value: true,
        },
        exactPageCount: {
            configurable: false,
            enumerable: false,
            value: projectedByIndex.size,
        },
        estimate: {
            configurable: false,
            enumerable: false,
            value: estimate,
        },
        estimateRange: {
            configurable: false,
            enumerable: false,
            value: estimateRange,
        },
        maximumWidth: {
            configurable: false,
            enumerable: false,
            value: maximumWidth,
        },
        maximumHeight: {
            configurable: false,
            enumerable: false,
            value: maximumHeight,
        },
        knownIndices: {
            configurable: false,
            enumerable: false,
            value: Object.freeze(projectedEntries.map((entry) => entry.index)),
        },
        hasExact: {
            configurable: false,
            enumerable: false,
            value: (index: number) => projectedByIndex.has(index),
        },
    });
    return collection;
}

export function isSparsePageMetricCollection(value: unknown): value is IPdfPageMetricCollection {
    return (
        isLazyIndexedCollection<IPdfPageMetric>(value) && (value as Partial<IPdfPageMetricCollection>).isSparsePageMetricCollection === true
    );
}

export function getPageMetricMaximum(
    pageMetrics: readonly IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>,
    dimension: 'width' | 'height',
) {
    if (isSparsePageMetricCollection(pageMetrics)) {
        return dimension === 'width' ? pageMetrics.maximumWidth : pageMetrics.maximumHeight;
    }

    let maximum = 0;
    if (
        (pageMetrics.length > PDF_PAGE_METRICS_DENSE_LIMIT || isExplicitSparsePageMetrics(pageMetrics)) &&
        !isLazyIndexedCollection(pageMetrics)
    ) {
        // A caller may hand the layout a raw sparse array instead of the
        // normalized collection. Own numeric keys are the only measured
        // pages, so do not probe every virtual hole just to find a maximum.
        for (const key of Object.keys(pageMetrics)) {
            if (!/^\d+$/.test(key)) {
                continue;
            }
            const index = Number(key);
            const metric = pageMetrics[index];
            if (isValidPageMetric(metric)) {
                maximum = Math.max(maximum, metric[dimension]);
            }
        }
        return maximum;
    }
    for (let index = 0; index < pageMetrics.length; index += 1) {
        const metric = getIndexedValue(pageMetrics, index);
        if (isValidPageMetric(metric)) {
            maximum = Math.max(maximum, metric[dimension]);
        }
    }
    return maximum;
}

export function cloneSparsePageMetrics(pageMetrics: readonly IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>) {
    const clone: IPdfPageMetric[] = [];
    if (isExplicitSparsePageMetrics(pageMetrics)) {
        markSparsePageMetrics(clone);
    }
    // Preserve the indexed snapshot contract without materializing holes. A
    // million-page source therefore keeps a million-length sparse array, not
    // a million metric objects.
    clone.length = pageMetrics.length;
    if (isLazyIndexedCollection<IPdfPageMetric>(pageMetrics)) {
        for (const index of (pageMetrics as Partial<IPdfPageMetricCollection>).knownIndices ?? []) {
            const metric = getIndexedValue(pageMetrics, index);
            if (isValidPageMetric(metric)) {
                clone[index] = clonePageMetric(metric);
            }
        }
        return clone;
    }

    for (const key of Object.keys(pageMetrics)) {
        if (!/^\d+$/.test(key)) {
            continue;
        }
        const index = Number(key);
        const metric = pageMetrics[index];
        if (isValidPageMetric(metric)) {
            clone[index] = clonePageMetric(metric);
        }
    }
    return clone;
}

export function forEachKnownPageMetric(
    pageMetrics: readonly IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>,
    callback: (metric: IPdfPageMetric, index: number) => void,
) {
    if (isLazyIndexedCollection<IPdfPageMetric>(pageMetrics)) {
        for (const index of (pageMetrics as Partial<IPdfPageMetricCollection>).knownIndices ?? []) {
            const metric = getIndexedValue(pageMetrics, index);
            if (isValidPageMetric(metric)) {
                callback(metric, index);
            }
        }
        return;
    }

    for (const key of Object.keys(pageMetrics)) {
        if (!/^\d+$/.test(key)) {
            continue;
        }
        const index = Number(key);
        const metric = pageMetrics[index];
        if (isValidPageMetric(metric)) {
            callback(metric, index);
        }
    }
}

export function normalizePageMetrics(options: {
    pageMetrics: IPdfPageMetric[];
    totalPages: number;
    fallbackWidth: number | null;
    fallbackHeight: number | null;
    viewRotation?: TPdfViewRotation;
    equalizeWidths?: boolean;
    sparse?: boolean;
}): IPdfPageMetric[] {
    const {pageMetrics, totalPages, fallbackWidth, fallbackHeight, viewRotation = 0, equalizeWidths = false, sparse = false} = options;

    if (totalPages <= 0) {
        return [];
    }

    const hasExplicitFallbackWidth =
        viewRotation === 90 || viewRotation === 270 ? isFinitePositive(fallbackHeight) : isFinitePositive(fallbackWidth);
    const safeFallbackWidth = isFinitePositive(fallbackWidth) ? fallbackWidth : 1;
    const safeFallbackHeight = isFinitePositive(fallbackHeight) ? fallbackHeight : 1;
    const fallbackMetric = {
        width: safeFallbackWidth,
        height: safeFallbackHeight,
    } satisfies IPdfPageMetric;
    const projectedFallbackMetric = projectPdfPageMetricForView(fallbackMetric, viewRotation);
    if (sparse || totalPages > PDF_PAGE_METRICS_DENSE_LIMIT || isExplicitSparsePageMetrics(pageMetrics)) {
        const knownEntries = collectKnownMetricEntries(pageMetrics, totalPages);
        // `IPdfPageMetric[]` remains the compatibility type used by the
        // viewer. The returned value is a lazy indexed collection at this
        // scale, with numeric reads supplied by its proxy.
        return createSparsePageMetrics({
            pageMetrics,
            totalPages,
            fallbackMetric: projectedFallbackMetric,
            hasExplicitFallbackWidth,
            entries: knownEntries,
            viewRotation,
            equalizeWidths,
        });
    }

    const projectedKnown = new Array<IPdfPageMetric | null>(totalPages);
    const knownWidths: number[] = [];
    for (let index = 0; index < totalPages; index += 1) {
        const metric = getIndexedValue(pageMetrics, index);
        if (isValidPageMetric(metric)) {
            const projected = projectPdfPageMetricForView(metric, viewRotation);
            projectedKnown[index] = projected;
            knownWidths.push(projected.width);
        } else {
            projectedKnown[index] = null;
        }
    }

    let effectiveFallbackMetric = projectedFallbackMetric;
    if (equalizeWidths) {
        const referenceWidth = resolveEqualizationReferenceWidth(
            knownWidths,
            hasExplicitFallbackWidth ? projectedFallbackMetric.width : null,
        );
        if (isFinitePositive(referenceWidth)) {
            effectiveFallbackMetric = equalizePageMetricToReferenceWidth(projectedFallbackMetric, referenceWidth);
            for (let index = 0; index < totalPages; index += 1) {
                const projected = projectedKnown[index];
                if (projected) {
                    projectedKnown[index] = equalizePageMetricToReferenceWidth(projected, referenceWidth);
                }
            }
        }
    }

    const nearestBefore: Array<IKnownMetricEntry | null> = Array.from({length: totalPages}, () => null);
    let previousKnownMetric: IKnownMetricEntry | null = null;

    for (let index = 0; index < totalPages; index += 1) {
        nearestBefore[index] = previousKnownMetric;
        const projected = projectedKnown[index];
        if (projected) {
            previousKnownMetric = {
                index,
                metric: projected,
            };
        }
    }

    const normalizedMetrics = new Array<IPdfPageMetric>(totalPages);
    let nextKnownMetric: IKnownMetricEntry | null = null;

    for (let index = totalPages - 1; index >= 0; index -= 1) {
        const projected = projectedKnown[index];
        if (projected) {
            normalizedMetrics[index] = projected;
            nextKnownMetric = {
                index,
                metric: projected,
            };
            continue;
        }

        const before = nearestBefore[index];
        const after = nextKnownMetric;
        const estimate =
            before && after
                ? index - before.index <= after.index - index
                    ? before.metric
                    : after.metric
                : (before?.metric ?? after?.metric ?? effectiveFallbackMetric);
        normalizedMetrics[index] = clonePageMetric(estimate);
    }

    return normalizedMetrics;
}
