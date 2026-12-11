import {snapLayoutDimension} from '@app/utils/snapLayoutDimension';
import type {TPdfViewMode} from '@contracts/shared';
import {requirePageIndex, requirePageNumber} from '@contracts/pageNumbers';
import type {TPageIndex} from '@contracts/pageNumbers';

import type {IPdfPageMetric} from '@app/types/pdfUi';
import {
    type IPdfPageLayoutBase,
    type IPdfPageLayoutMetrics,
    type IPdfPerRowHeightPrefix,
    type TPdfLayoutRowScaleMode,
} from '@app/modules/document-viewer/layout/pdfPageLayoutMetrics';
import {ZOOM} from '@app/constants/pdfLayout';
import {getPageNumbersForViewMode} from '@app/modules/document-viewer/layout/getPageRowBoundsForViewMode';
import {resolveFitHeightRowScale} from '@app/modules/document-viewer/layout/resolveFitLayout';
import {createLazyIndexedCollection} from '@app/modules/document-viewer/virtualization/pageVirtualization';
import {
    getIndexedValue,
    getPageMetricMaximum,
    isSparsePageMetricCollection,
    PDF_PAGE_METRICS_CHUNK_SIZE,
    PDF_PAGE_METRICS_DENSE_LIMIT,
    type IPdfLazyIndexedCollection,
} from '@app/modules/document-viewer/layout/normalizePageMetrics';

const baseCache = new WeakMap<object, Map<string, IPdfPageLayoutBase>>();
const MAX_CACHED_BASES_PER_METRICS = 4;

function normalizeSpacing(value: number, fallback = 0) {
    return Number.isFinite(value) ? Math.max(0, value) : fallback;
}

function resolveSafeLayoutSpacing(options: {gap: number; paddingTop: number; paddingBottom?: number}) {
    const paddingTop = normalizeSpacing(options.paddingTop);
    return {
        gap: normalizeSpacing(options.gap),
        paddingTop,
        paddingBottom: typeof options.paddingBottom === 'number' ? normalizeSpacing(options.paddingBottom, paddingTop) : paddingTop,
    };
}

function buildPrefixSums(values: readonly number[]) {
    const prefixSums = new Array<number>(values.length);
    for (let index = 0; index < values.length; index += 1) {
        prefixSums[index] = (values[index] ?? 0) + (prefixSums[index - 1] ?? 0);
    }
    return prefixSums;
}

function getLayoutRowCount(totalPages: number, viewMode: TPdfViewMode) {
    if (viewMode === 'single' || totalPages <= 1) {
        return totalPages;
    }
    return viewMode === 'facing' ? Math.ceil(totalPages / 2) : 1 + Math.ceil((totalPages - 1) / 2);
}

function getLayoutRowStart(rowIndex: number, totalPages: number, viewMode: TPdfViewMode) {
    if (viewMode === 'single' || totalPages <= 1) {
        return rowIndex + 1;
    }
    return viewMode === 'facing' ? rowIndex * 2 + 1 : rowIndex === 0 ? 1 : rowIndex * 2;
}

function getLayoutRowEnd(rowIndex: number, totalPages: number, viewMode: TPdfViewMode) {
    const start = getLayoutRowStart(rowIndex, totalPages, viewMode);
    if (viewMode === 'single' || totalPages <= 1) {
        return start;
    }
    return viewMode === 'facing' ? Math.min(totalPages, start + 1) : rowIndex === 0 ? 1 : Math.min(totalPages, start + 1);
}

function getLayoutRowIndex(pageIndex: TPageIndex, totalPages: number, viewMode: TPdfViewMode) {
    if (viewMode === 'single' || totalPages <= 1) {
        return pageIndex;
    }
    return viewMode === 'facing' ? Math.floor(pageIndex / 2) : pageIndex === 0 ? 0 : 1 + Math.floor((pageIndex - 1) / 2);
}

function getMetricDimension(
    pageMetrics: IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>,
    pageIndex: TPageIndex,
    dimension: 'width' | 'height',
) {
    const metric = getIndexedValue(pageMetrics, pageIndex);
    const value = metric?.[dimension];
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0;
}

function getMetricEstimateDimension(
    pageMetrics: IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>,
    pageIndex: TPageIndex,
    dimension: 'width' | 'height',
) {
    const metric = isSparsePageMetricCollection(pageMetrics) ? pageMetrics.estimate(pageIndex) : getIndexedValue(pageMetrics, pageIndex);
    const value = metric?.[dimension];
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0;
}

function getRowHeight(rowIndex: number, totalPages: number, viewMode: TPdfViewMode, getDimension: (pageIndex: TPageIndex) => number) {
    const start = getLayoutRowStart(rowIndex, totalPages, viewMode) - 1;
    const end = getLayoutRowEnd(rowIndex, totalPages, viewMode) - 1;
    let height = 0;
    for (let index = start; index <= end; index += 1) {
        height = Math.max(height, getDimension(requirePageIndex(index)));
    }
    return height;
}

function getEstimatedRowStarts(
    pageMetrics: IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>,
    totalPages: number,
    viewMode: TPdfViewMode,
) {
    if (!isSparsePageMetricCollection(pageMetrics)) {
        return [0];
    }

    const rowCount = getLayoutRowCount(totalPages, viewMode);
    const knownIndices = pageMetrics.knownIndices;
    const starts = new Set([0]);
    for (let index = 1; index < knownIndices.length; index += 1) {
        const metricChangeIndex = Math.floor((knownIndices[index - 1]! + knownIndices[index]!) / 2) + 1;
        const rowIndex = getLayoutRowIndex(requirePageIndex(metricChangeIndex), totalPages, viewMode);
        starts.add(rowIndex);
        // Isolate a mixed pair before following rows use only the new estimate.
        if (getLayoutRowStart(rowIndex, totalPages, viewMode) !== metricChangeIndex + 1) {
            starts.add(rowIndex + 1);
        }
    }
    return [...starts].filter((row) => row < rowCount);
}

function findFirstAtOrAfter(values: readonly number[], target: number) {
    let low = 0;
    let high = values.length;
    while (low < high) {
        const middle = low + Math.floor((high - low) / 2);
        const middleValue = values[middle];
        if (middleValue === undefined) {
            return low;
        }
        if (middleValue < target) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    return low;
}

interface ISparsePrefixDeltaNode {
    key: number;
    value: number;
    height: number;
    subtreeTotal: number;
    left: ISparsePrefixDeltaNode | null;
    right: ISparsePrefixDeltaNode | null;
}

function getSparsePrefixDeltaHeight(node: ISparsePrefixDeltaNode | null) {
    return node?.height ?? 0;
}

function getSparsePrefixDeltaTotal(node: ISparsePrefixDeltaNode | null) {
    return node?.subtreeTotal ?? 0;
}

function refreshSparsePrefixDeltaNode(node: ISparsePrefixDeltaNode) {
    node.height = 1 + Math.max(getSparsePrefixDeltaHeight(node.left), getSparsePrefixDeltaHeight(node.right));
    node.subtreeTotal = node.value + getSparsePrefixDeltaTotal(node.left) + getSparsePrefixDeltaTotal(node.right);
    return node;
}

function rotateSparsePrefixDeltaLeft(node: ISparsePrefixDeltaNode) {
    const pivot = node.right;
    if (!pivot) {
        return node;
    }
    node.right = pivot.left;
    pivot.left = refreshSparsePrefixDeltaNode(node);
    return refreshSparsePrefixDeltaNode(pivot);
}

function rotateSparsePrefixDeltaRight(node: ISparsePrefixDeltaNode) {
    const pivot = node.left;
    if (!pivot) {
        return node;
    }
    node.left = pivot.right;
    pivot.right = refreshSparsePrefixDeltaNode(node);
    return refreshSparsePrefixDeltaNode(pivot);
}

function rebalanceSparsePrefixDeltaNode(node: ISparsePrefixDeltaNode) {
    const refreshed = refreshSparsePrefixDeltaNode(node);
    const balance = getSparsePrefixDeltaHeight(refreshed.left) - getSparsePrefixDeltaHeight(refreshed.right);
    if (balance > 1) {
        const left = refreshed.left;
        if (!left) {
            return refreshed;
        }
        if (getSparsePrefixDeltaHeight(left.left) < getSparsePrefixDeltaHeight(left.right)) {
            refreshed.left = rotateSparsePrefixDeltaLeft(left);
        }
        return rotateSparsePrefixDeltaRight(refreshed);
    }
    if (balance < -1) {
        const right = refreshed.right;
        if (!right) {
            return refreshed;
        }
        if (getSparsePrefixDeltaHeight(right.right) < getSparsePrefixDeltaHeight(right.left)) {
            refreshed.right = rotateSparsePrefixDeltaRight(right);
        }
        return rotateSparsePrefixDeltaLeft(refreshed);
    }
    return refreshed;
}

function setSparsePrefixDelta(node: ISparsePrefixDeltaNode | null, key: number, value: number): ISparsePrefixDeltaNode {
    if (!node) {
        return {
            key,
            value,
            height: 1,
            subtreeTotal: value,
            left: null,
            right: null,
        };
    }

    if (key < node.key) {
        node.left = setSparsePrefixDelta(node.left, key, value);
    } else if (key > node.key) {
        node.right = setSparsePrefixDelta(node.right, key, value);
    } else {
        node.value = value;
        return refreshSparsePrefixDeltaNode(node);
    }

    return rebalanceSparsePrefixDeltaNode(node);
}

function getSparsePrefixDeltaMinimum(node: ISparsePrefixDeltaNode) {
    let current = node;
    while (current.left) {
        current = current.left;
    }
    return current;
}

function removeSparsePrefixDelta(node: ISparsePrefixDeltaNode | null, key: number): ISparsePrefixDeltaNode | null {
    if (!node) {
        return null;
    }

    if (key < node.key) {
        node.left = removeSparsePrefixDelta(node.left, key);
    } else if (key > node.key) {
        node.right = removeSparsePrefixDelta(node.right, key);
    } else {
        if (!node.left) {
            return node.right;
        }
        if (!node.right) {
            return node.left;
        }
        const successor = getSparsePrefixDeltaMinimum(node.right);
        node.key = successor.key;
        node.value = successor.value;
        node.right = removeSparsePrefixDelta(node.right, successor.key);
    }

    return rebalanceSparsePrefixDeltaNode(node);
}

function getSparsePrefixDeltaBefore(node: ISparsePrefixDeltaNode | null, key: number) {
    let total = 0;
    let current = node;
    while (current) {
        if (current.key >= key) {
            current = current.left;
            continue;
        }
        total += current.value + getSparsePrefixDeltaTotal(current.left);
        current = current.right;
    }
    return total;
}

function createChunkedPrefixSums(
    length: number,
    valueAt: (index: number) => number,
    estimateBlockTotal: (start: number, end: number) => number,
    estimatePrefixAt: (end: number) => number,
) {
    const blockSize = PDF_PAGE_METRICS_CHUNK_SIZE;
    const blockValues = new Map<number, number[]>();
    const maxCachedBlocks = 32;
    // Exact blocks are sparse corrections to the estimated default runs. The
    // AVL tree stores subtree sums, so a prefix query needs O(log n) exact
    // corrections without retaining one prefix value for every block.
    let exactBlockDeltas: ISparsePrefixDeltaNode | null = null;

    function getBlockValues(blockIndex: number) {
        const cached = blockValues.get(blockIndex);
        if (cached) {
            blockValues.delete(blockIndex);
            blockValues.set(blockIndex, cached);
            return cached;
        }

        const start = blockIndex * blockSize;
        const end = Math.min(length, start + blockSize);
        const values = new Array<number>(Math.max(0, end - start));
        let total = 0;
        for (let index = start; index < end; index += 1) {
            const value = valueAt(index);
            values[index - start] = value;
            total += value;
        }
        const estimatedTotal = getEstimatedBlockTotal(blockIndex);
        const delta = total - estimatedTotal;
        exactBlockDeltas =
            delta === 0 ? removeSparsePrefixDelta(exactBlockDeltas, blockIndex) : setSparsePrefixDelta(exactBlockDeltas, blockIndex, delta);
        blockValues.set(blockIndex, values);
        while (blockValues.size > maxCachedBlocks) {
            const oldest = blockValues.keys().next().value;
            if (oldest === undefined) {
                break;
            }
            blockValues.delete(oldest);
        }
        return values;
    }

    function getEstimatedBlockTotal(blockIndex: number) {
        const start = blockIndex * blockSize;
        const end = Math.min(length, start + blockSize);
        return estimateBlockTotal(start, end);
    }

    function getBlockPrefix(blockIndex: number) {
        const blockStart = blockIndex * blockSize;
        return estimatePrefixAt(blockStart) + getSparsePrefixDeltaBefore(exactBlockDeltas, blockIndex);
    }

    return createLazyIndexedCollection<number>({
        length,
        getValue: (index) => {
            const blockIndex = Math.floor(index / blockSize);
            const values = getBlockValues(blockIndex);
            let prefix = getBlockPrefix(blockIndex);
            for (let offset = 0; offset <= index % blockSize; offset += 1) {
                prefix += values[offset] ?? 0;
            }
            return prefix;
        },
        chunkSize: blockSize,
        maxCachedChunks: maxCachedBlocks,
        cacheValues: false,
    });
}

function buildDensePageLayoutBase(options: {pageMetrics: IPdfPageMetric[]; totalPages: number; viewMode: TPdfViewMode}) {
    const pageWidths = new Array<number>(options.totalPages);
    const pageHeights = new Array<number>(options.totalPages);
    for (let index = 0; index < options.totalPages; index += 1) {
        const pageIndex = requirePageIndex(index);
        pageWidths[index] = getMetricDimension(options.pageMetrics, pageIndex, 'width');
        pageHeights[index] = getMetricDimension(options.pageMetrics, pageIndex, 'height');
    }

    const pageRowIndices = Array.from({length: options.totalPages}, () => 0);
    const rowStartPages: number[] = [];
    const rowEndPages: number[] = [];
    const rowHeights: number[] = [];
    const maxRowBaseWidthByColumns = new Map<number, number>();
    let minRowHeight = Number.POSITIVE_INFINITY;
    let maxRowHeight = 0;
    let rowIndex = 0;

    for (let pageNumber = 1; pageNumber <= options.totalPages;) {
        const rowPages = getPageNumbersForViewMode({
            pageNumber: requirePageNumber(pageNumber, options.totalPages),
            viewMode: options.viewMode,
            totalPages: options.totalPages,
        });
        const rowEndPage = rowPages[rowPages.length - 1] ?? pageNumber;
        const rowHeight = Math.max(...rowPages.map((rowPage) => pageHeights[rowPage - 1] ?? 0));
        const rowBaseWidth = rowPages.reduce((sum, rowPage) => sum + (pageWidths[rowPage - 1] ?? 0), 0);
        rowStartPages.push(pageNumber);
        rowEndPages.push(rowEndPage);
        rowHeights.push(rowHeight);
        if (rowHeight > 0 && rowHeight < minRowHeight) {
            minRowHeight = rowHeight;
        }
        if (rowHeight > maxRowHeight) {
            maxRowHeight = rowHeight;
        }
        maxRowBaseWidthByColumns.set(rowPages.length, Math.max(maxRowBaseWidthByColumns.get(rowPages.length) ?? 0, rowBaseWidth));
        for (const rowPage of rowPages) {
            pageRowIndices[rowPage - 1] = rowIndex;
        }
        pageNumber = rowEndPage + 1;
        rowIndex += 1;
    }

    return Object.freeze({
        totalPages: options.totalPages,
        isSparse: false,
        maxPageWidth: pageWidths.reduce((maxWidth, pageWidth) => (pageWidth > maxWidth ? pageWidth : maxWidth), 0),
        maxPageHeight: pageHeights.reduce((maxHeight, pageHeight) => (pageHeight > maxHeight ? pageHeight : maxHeight), 0),
        minRowHeight: Number.isFinite(minRowHeight) ? minRowHeight : 0,
        maxRowHeight,
        maxRowBaseWidthByColumns,
        pageWidths: Object.freeze(pageWidths),
        pageHeights: Object.freeze(pageHeights),
        pageHeightPrefixSums: Object.freeze(buildPrefixSums(pageHeights)),
        pageRowIndices: Object.freeze(pageRowIndices),
        rowStartPages: Object.freeze(rowStartPages),
        rowEndPages: Object.freeze(rowEndPages),
        rowHeights: Object.freeze(rowHeights),
        rowHeightPrefixSums: Object.freeze(buildPrefixSums(rowHeights)),
    }) satisfies IPdfPageLayoutBase;
}

function buildSparsePageLayoutBase(options: {
    pageMetrics: IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>;
    totalPages: number;
    viewMode: TPdfViewMode;
}) {
    const rowCount = getLayoutRowCount(options.totalPages, options.viewMode);
    const pageWidths = createLazyIndexedCollection<number>({
        length: options.totalPages,
        getValue: (index) => getMetricDimension(options.pageMetrics, requirePageIndex(index), 'width'),
    });
    const pageHeights = createLazyIndexedCollection<number>({
        length: options.totalPages,
        getValue: (index) => getMetricDimension(options.pageMetrics, requirePageIndex(index), 'height'),
    });
    const pageRowIndices = createLazyIndexedCollection<number>({
        length: options.totalPages,
        getValue: (index) => getLayoutRowIndex(requirePageIndex(index), options.totalPages, options.viewMode),
    });
    const rowStartPages = createLazyIndexedCollection<number>({
        length: rowCount,
        getValue: (rowIndex) => getLayoutRowStart(rowIndex, options.totalPages, options.viewMode),
    });
    const rowEndPages = createLazyIndexedCollection<number>({
        length: rowCount,
        getValue: (rowIndex) => getLayoutRowEnd(rowIndex, options.totalPages, options.viewMode),
    });
    const rowHeights = createLazyIndexedCollection<number>({
        length: rowCount,
        getValue: (rowIndex) => {
            return getRowHeight(rowIndex, options.totalPages, options.viewMode, (index) =>
                getMetricDimension(options.pageMetrics, requirePageIndex(index), 'height'),
            );
        },
    });
    const estimatePageHeightRange = (start: number, end: number) =>
        isSparsePageMetricCollection(options.pageMetrics)
            ? options.pageMetrics.estimateRange(start, end, 'height')
            : getMetricEstimateDimension(options.pageMetrics, requirePageIndex(start), 'height') * (end - start);
    const pageHeightPrefixSums = createChunkedPrefixSums(
        options.totalPages,
        (index) => getMetricDimension(options.pageMetrics, requirePageIndex(index), 'height'),
        estimatePageHeightRange,
        (end) => estimatePageHeightRange(0, end),
    );
    const estimatedRowStarts = getEstimatedRowStarts(options.pageMetrics, options.totalPages, options.viewMode);
    const estimatedRowHeights = estimatedRowStarts.map((row) =>
        getRowHeight(row, options.totalPages, options.viewMode, (index) =>
            getMetricEstimateDimension(options.pageMetrics, index, 'height'),
        ),
    );
    // The immutable layout owns these run totals. Re-reading a row's top
    // needs one prefix lookup, not another walk through every measured page.
    const estimatedRowPrefixes = buildPrefixSums(
        estimatedRowStarts.map((start, index) => ((estimatedRowStarts[index + 1] ?? rowCount) - start) * estimatedRowHeights[index]!),
    );
    const estimateRowHeightPrefix = (end: number) => {
        const index = Math.max(0, findFirstAtOrAfter(estimatedRowStarts, end) - 1);
        return (estimatedRowPrefixes[index - 1] ?? 0) + (end - estimatedRowStarts[index]!) * estimatedRowHeights[index]!;
    };
    const rowHeightPrefixSums = createChunkedPrefixSums(
        rowCount,
        (rowIndex) =>
            getRowHeight(rowIndex, options.totalPages, options.viewMode, (index) =>
                getMetricDimension(options.pageMetrics, requirePageIndex(index), 'height'),
            ),
        (start, end) => estimateRowHeightPrefix(end) - estimateRowHeightPrefix(start),
        estimateRowHeightPrefix,
    );
    const exactRowIndexSet = new Set<number>();
    if (isSparsePageMetricCollection(options.pageMetrics)) {
        for (const knownIndex of options.pageMetrics.knownIndices) {
            if (knownIndex >= 0 && knownIndex < options.totalPages) {
                exactRowIndexSet.add(getLayoutRowIndex(requirePageIndex(knownIndex), options.totalPages, options.viewMode));
            }
        }
    }
    const exactRowIndices = [...exactRowIndexSet].sort((left, right) => left - right);
    let minRowHeight = Number.POSITIVE_INFINITY;
    let maxRowHeight = 0;
    for (const height of estimatedRowHeights) {
        if (height > 0 && height < minRowHeight) {
            minRowHeight = height;
        }
        if (height > maxRowHeight) {
            maxRowHeight = height;
        }
    }
    for (const rowIndex of exactRowIndices) {
        const height = getRowHeight(rowIndex, options.totalPages, options.viewMode, (index) =>
            getMetricDimension(options.pageMetrics, requirePageIndex(index), 'height'),
        );
        if (height > 0 && height < minRowHeight) {
            minRowHeight = height;
        }
        if (height > maxRowHeight) {
            maxRowHeight = height;
        }
    }

    return Object.freeze({
        totalPages: options.totalPages,
        isSparse: true,
        maxPageWidth: getPageMetricMaximum(options.pageMetrics, 'width'),
        maxPageHeight: getPageMetricMaximum(options.pageMetrics, 'height'),
        minRowHeight: Number.isFinite(minRowHeight) ? minRowHeight : 0,
        maxRowHeight,
        estimatedRowStarts: Object.freeze(estimatedRowStarts),
        estimatedRowHeights: Object.freeze(estimatedRowHeights),
        exactRowIndices: Object.freeze(exactRowIndices),
        pageWidths,
        pageHeights,
        pageHeightPrefixSums,
        pageRowIndices,
        rowStartPages,
        rowEndPages,
        rowHeights,
        rowHeightPrefixSums,
    }) as IPdfPageLayoutBase;
}

function buildPageLayoutBase(options: {
    pageMetrics: IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>;
    pageMetricsVersion: number;
    totalPages: number;
    viewMode: TPdfViewMode;
}) {
    const cacheKey = [options.pageMetricsVersion, options.totalPages, options.viewMode].join(':');
    const metricsObject = options.pageMetrics as object;
    const cached = baseCache.get(metricsObject)?.get(cacheKey);
    if (cached) {
        return cached;
    }

    const base =
        options.totalPages > PDF_PAGE_METRICS_DENSE_LIMIT || isSparsePageMetricCollection(options.pageMetrics)
            ? buildSparsePageLayoutBase(options)
            : buildDensePageLayoutBase({
                  pageMetrics: options.pageMetrics,
                  totalPages: options.totalPages,
                  viewMode: options.viewMode,
              });

    const metricsCache = baseCache.get(metricsObject) ?? new Map<string, IPdfPageLayoutBase>();
    metricsCache.set(cacheKey, base);
    while (metricsCache.size > MAX_CACHED_BASES_PER_METRICS) {
        const oldest = metricsCache.keys().next().value;
        if (oldest === undefined) {
            break;
        }
        metricsCache.delete(oldest);
    }
    baseCache.set(metricsObject, metricsCache);
    return base;
}

const MIN_FIT_SCALE = ZOOM.FIT_MIN;
const MAX_FIT_SCALE = ZOOM.MAX;

function resolveScaledFitHeight(
    rowBaseHeight: number,
    targetRowHeight: number,
    fallbackScale: number,
    dimensionRoundStep: number | undefined,
) {
    if (rowBaseHeight <= 0) {
        return 0;
    }
    return snapLayoutDimension(rowBaseHeight * resolveFitHeightRowScale(targetRowHeight, rowBaseHeight, fallbackScale), dimensionRoundStep);
}

/**
 * Snapped vertical row-height prefix for uniform scale mode when mounted pages
 * snap to a device-pixel CSS grid (`dimensionRoundStep >= 1`).
 */
function buildSnappedUniformRowHeightPrefix(base: IPdfPageLayoutBase, scale: number, dimensionRoundStep: number): IPdfPerRowHeightPrefix {
    const rowCount = base.rowHeights.length;
    if (rowCount === 0) {
        return {sumBefore: () => 0};
    }

    const minRowHeight = base.minRowHeight ?? 0;
    const maxRowHeight = base.maxRowHeight ?? 0;
    if (minRowHeight > 0 && Math.abs(maxRowHeight - minRowHeight) <= 1e-9) {
        const snappedHeight = snapLayoutDimension(minRowHeight * scale, dimensionRoundStep);
        return {
            sumBefore: (rowCountBefore) => Math.max(0, Math.min(rowCount, rowCountBefore)) * snappedHeight,
        };
    }

    if (!base.isSparse) {
        const prefixes = new Float64Array(rowCount);
        let running = 0;
        for (let rowIndex = 0; rowIndex < rowCount; rowIndex += 1) {
            running += snapLayoutDimension((base.rowHeights[rowIndex] ?? 0) * scale, dimensionRoundStep);
            prefixes[rowIndex] = running;
        }
        return {
            sumBefore: (rowCountBefore) => {
                const count = Math.max(0, Math.min(rowCount, rowCountBefore));
                return count <= 0 ? 0 : (prefixes[count - 1] ?? 0);
            },
        };
    }

    const estimatedStarts = base.estimatedRowStarts ?? [0];
    const estimatedHeights = base.estimatedRowHeights ?? [base.maxPageHeight];
    const estimatedScaledHeights = estimatedHeights.map((height) => snapLayoutDimension(height * scale, dimensionRoundStep));
    const estimatedScaledPrefixes = buildPrefixSums(
        estimatedStarts.map((start, index) => ((estimatedStarts[index + 1] ?? rowCount) - start) * (estimatedScaledHeights[index] ?? 0)),
    );
    const estimateScaledPrefix = (end: number) => {
        if (end <= 0) {
            return 0;
        }
        const index = Math.max(0, findFirstAtOrAfter(estimatedStarts, end) - 1);
        return (estimatedScaledPrefixes[index - 1] ?? 0) + (end - (estimatedStarts[index] ?? 0)) * (estimatedScaledHeights[index] ?? 0);
    };

    const exactDeltaRows: number[] = [];
    const exactDeltaPrefixes: number[] = [];
    let runningExactDelta = 0;
    for (const rowIndex of base.exactRowIndices ?? []) {
        if (rowIndex < 0 || rowIndex >= rowCount) {
            continue;
        }
        const actualScaled = snapLayoutDimension((base.rowHeights[rowIndex] ?? 0) * scale, dimensionRoundStep);
        const runIndex = Math.max(0, findFirstAtOrAfter(estimatedStarts, rowIndex + 1) - 1);
        const estimatedScaled = estimatedScaledHeights[runIndex] ?? 0;
        const delta = actualScaled - estimatedScaled;
        if (Math.abs(delta) > 1e-9) {
            runningExactDelta += delta;
            exactDeltaRows.push(rowIndex);
            exactDeltaPrefixes.push(runningExactDelta);
        }
    }
    return {
        sumBefore: (rowCountBefore) => {
            const count = Math.max(0, Math.min(rowCount, rowCountBefore));
            const exactPos = findFirstAtOrAfter(exactDeltaRows, count) - 1;
            return estimateScaledPrefix(count) + (exactPos >= 0 ? (exactDeltaPrefixes[exactPos] ?? 0) : 0);
        },
    };
}

/**
 * F2 scale-independent vertical prefix for per-row continuous Fit Height.
 * Every unclamped row has rendered height `targetRowHeight`, so ordinary
 * dense and sparse documents evaluate `rowTop` in O(1) without allocating a
 * prefix array or walking measured rows.
 */
function buildPerRowHeightPrefix(
    base: IPdfPageLayoutBase,
    targetRowHeight: number,
    fallbackScale: number,
    dimensionRoundStep: number | undefined,
): IPdfPerRowHeightPrefix {
    const rowCount = base.rowHeights.length;
    if (rowCount === 0) {
        return {sumBefore: () => 0};
    }

    const snappedTargetRowHeight = snapLayoutDimension(targetRowHeight, dimensionRoundStep);
    const minRowHeight = base.minRowHeight ?? 0;
    const maxRowHeight = base.maxRowHeight ?? 0;
    if (minRowHeight > 0 && minRowHeight >= targetRowHeight / MAX_FIT_SCALE && maxRowHeight <= targetRowHeight / MIN_FIT_SCALE) {
        return {
            sumBefore: (rowCountBefore) => Math.max(0, Math.min(rowCount, rowCountBefore)) * snappedTargetRowHeight,
        };
    }

    if (!base.isSparse) {
        const clampedIndices: number[] = [];
        const clampedDeltaPrefixes: number[] = [];
        let runningDelta = 0;
        for (let rowIndex = 0; rowIndex < rowCount; rowIndex += 1) {
            const scaledHeight = resolveScaledFitHeight(base.rowHeights[rowIndex] ?? 0, targetRowHeight, fallbackScale, dimensionRoundStep);
            const delta = scaledHeight - snappedTargetRowHeight;
            if (Math.abs(delta) > 1e-9) {
                runningDelta += delta;
                clampedIndices.push(rowIndex);
                clampedDeltaPrefixes.push(runningDelta);
            }
        }
        return {
            sumBefore: (rowCountBefore) => {
                const count = Math.max(0, Math.min(rowCount, rowCountBefore));
                const deltaPosition = findFirstAtOrAfter(clampedIndices, count) - 1;
                return count * snappedTargetRowHeight + (deltaPosition >= 0 ? (clampedDeltaPrefixes[deltaPosition] ?? 0) : 0);
            },
        };
    }

    const estimatedStarts = base.estimatedRowStarts ?? [0];
    const estimatedHeights = base.estimatedRowHeights ?? [base.maxPageHeight];
    const estimatedScaledHeights = estimatedHeights.map((height) =>
        resolveScaledFitHeight(height, targetRowHeight, fallbackScale, dimensionRoundStep),
    );
    const estimatedScaledPrefixes = buildPrefixSums(
        estimatedStarts.map((start, index) => ((estimatedStarts[index + 1] ?? rowCount) - start) * (estimatedScaledHeights[index] ?? 0)),
    );
    const estimateScaledPrefix = (end: number) => {
        if (end <= 0) {
            return 0;
        }
        const index = Math.max(0, findFirstAtOrAfter(estimatedStarts, end) - 1);
        return (estimatedScaledPrefixes[index - 1] ?? 0) + (end - (estimatedStarts[index] ?? 0)) * (estimatedScaledHeights[index] ?? 0);
    };

    const exactDeltaRows: number[] = [];
    const exactDeltaPrefixes: number[] = [];
    let runningExactDelta = 0;
    for (const rowIndex of base.exactRowIndices ?? []) {
        if (rowIndex < 0 || rowIndex >= rowCount) {
            continue;
        }
        const actualScaled = resolveScaledFitHeight(base.rowHeights[rowIndex] ?? 0, targetRowHeight, fallbackScale, dimensionRoundStep);
        const runIndex = Math.max(0, findFirstAtOrAfter(estimatedStarts, rowIndex + 1) - 1);
        const estimatedScaled = estimatedScaledHeights[runIndex] ?? 0;
        const delta = actualScaled - estimatedScaled;
        if (Math.abs(delta) > 1e-9) {
            runningExactDelta += delta;
            exactDeltaRows.push(rowIndex);
            exactDeltaPrefixes.push(runningExactDelta);
        }
    }
    return {
        sumBefore: (rowCountBefore) => {
            const count = Math.max(0, Math.min(rowCount, rowCountBefore));
            const exactPos = findFirstAtOrAfter(exactDeltaRows, count) - 1;
            return estimateScaledPrefix(count) + (exactPos >= 0 ? (exactDeltaPrefixes[exactPos] ?? 0) : 0);
        },
    };
}

function createMaxRenderedRowWidthResolver(options: {
    base: IPdfPageLayoutBase;
    scale: number;
    rowScaleMode: TPdfLayoutRowScaleMode;
    targetRowHeight: number | undefined;
    dimensionRoundStep: number | undefined;
    gap: number;
}) {
    let cached: number | null = null;
    const {base, scale, rowScaleMode, targetRowHeight, dimensionRoundStep, gap} = options;
    const resolveRowWidth = (rowIndex: number) => {
        const startPage = base.rowStartPages[rowIndex] ?? rowIndex + 1;
        const endPage = base.rowEndPages[rowIndex] ?? startPage;
        const rowScale =
            rowScaleMode === 'fit-height' && targetRowHeight !== undefined && targetRowHeight > 0
                ? resolveFitHeightRowScale(targetRowHeight, base.rowHeights[rowIndex] ?? 0, scale)
                : scale;
        let width = 0;
        for (let page = startPage; page <= endPage; page += 1) {
            width += snapLayoutDimension((base.pageWidths[page - 1] ?? 0) * rowScale, dimensionRoundStep);
        }
        return width + Math.max(0, endPage - startPage) * gap;
    };

    return () => {
        if (cached !== null) {
            return cached;
        }
        let maxWidth = 0;
        if (!base.isSparse && rowScaleMode === 'uniform' && dimensionRoundStep === undefined && base.maxRowBaseWidthByColumns) {
            for (const [columns, baseWidth] of base.maxRowBaseWidthByColumns) {
                maxWidth = Math.max(maxWidth, baseWidth * scale + Math.max(0, columns - 1) * gap);
            }
            cached = maxWidth;
            return cached;
        }
        const rowCount = base.rowStartPages.length;
        if (!base.isSparse) {
            for (let rowIndex = 0; rowIndex < rowCount; rowIndex += 1) {
                const width = resolveRowWidth(rowIndex);
                if (width > maxWidth) {
                    maxWidth = width;
                }
            }
            cached = maxWidth;
            return cached;
        }
        const candidateRows = new Set<number>();
        if (rowCount > 0) {
            candidateRows.add(0);
            if (rowCount > 1) {
                candidateRows.add(1);
            }
            candidateRows.add(rowCount - 1);
            if (rowCount > 2) {
                candidateRows.add(rowCount - 2);
            }
        }
        for (const start of base.estimatedRowStarts ?? []) {
            if (start >= 0 && start < rowCount) {
                candidateRows.add(start);
                if (start + 1 < rowCount) {
                    candidateRows.add(start + 1);
                }
            }
        }
        for (const exactRow of base.exactRowIndices ?? []) {
            if (exactRow >= 0 && exactRow < rowCount) {
                candidateRows.add(exactRow);
            }
        }
        for (const rowIndex of candidateRows) {
            const width = resolveRowWidth(rowIndex);
            if (width > maxWidth) {
                maxWidth = width;
            }
        }
        cached = maxWidth;
        return cached;
    };
}

/**
 * `pageMetrics` may be a dense array for ordinary documents or a lazy indexed
 * collection returned by `normalizePageMetrics` for large documents. The
 * layout keeps the same indexed interface in both cases, but sparse layouts
 * build row and prefix chunks only when a caller asks for that geometry.
 */
export function buildPageLayoutMetrics(options: {
    pageMetrics: IPdfPageMetric[] | IPdfLazyIndexedCollection<IPdfPageMetric>;
    pageMetricsVersion?: number;
    totalPages: number;
    viewMode: TPdfViewMode;
    scale: number;
    rowScaleMode?: TPdfLayoutRowScaleMode;
    targetRowHeight?: number | null | undefined;
    dimensionRoundStep?: number | null | undefined;
    gap: number;
    paddingTop: number;
    paddingBottom?: number;
}): IPdfPageLayoutMetrics | null {
    const usePerRowFitHeight =
        options.rowScaleMode === 'fit-height' &&
        typeof options.targetRowHeight === 'number' &&
        Number.isFinite(options.targetRowHeight) &&
        options.targetRowHeight > 0;
    if (options.totalPages <= 0 || (!usePerRowFitHeight && (!Number.isFinite(options.scale) || options.scale <= 0))) {
        return null;
    }

    const base = buildPageLayoutBase({
        pageMetrics: options.pageMetrics,
        pageMetricsVersion: options.pageMetricsVersion ?? 0,
        totalPages: options.totalPages,
        viewMode: options.viewMode,
    });

    const {gap, paddingTop, paddingBottom} = resolveSafeLayoutSpacing({
        gap: options.gap,
        paddingTop: options.paddingTop,
        ...(options.paddingBottom !== undefined ? {paddingBottom: options.paddingBottom} : {}),
    });
    const safeScale = Number.isFinite(options.scale) && options.scale > 0 ? options.scale : 1;
    const dimensionRoundStep =
        typeof options.dimensionRoundStep === 'number' && Number.isFinite(options.dimensionRoundStep) && options.dimensionRoundStep >= 1
            ? Math.floor(options.dimensionRoundStep)
            : undefined;
    if (!usePerRowFitHeight) {
        if (dimensionRoundStep === undefined) {
            return {
                base,
                scale: safeScale,
                gap,
                paddingTop,
                paddingBottom,
            };
        }
        return {
            base,
            scale: safeScale,
            dimensionRoundStep,
            perRowHeightPrefix: buildSnappedUniformRowHeightPrefix(base, safeScale, dimensionRoundStep),
            resolveMaxRenderedRowWidth: createMaxRenderedRowWidthResolver({
                base,
                scale: safeScale,
                rowScaleMode: 'uniform',
                targetRowHeight: undefined,
                dimensionRoundStep,
                gap,
            }),
            gap,
            paddingTop,
            paddingBottom,
        };
    }
    const targetRowHeight = options.targetRowHeight!;
    const perRowHeightPrefix = buildPerRowHeightPrefix(base, targetRowHeight, safeScale, dimensionRoundStep);
    return {
        base,
        scale: safeScale,
        rowScaleMode: 'fit-height',
        targetRowHeight,
        ...(dimensionRoundStep === undefined ? {} : {dimensionRoundStep}),
        perRowHeightPrefix,
        resolveMaxRenderedRowWidth: createMaxRenderedRowWidthResolver({
            base,
            scale: safeScale,
            rowScaleMode: 'fit-height',
            targetRowHeight,
            dimensionRoundStep,
            gap,
        }),
        gap,
        paddingTop,
        paddingBottom,
    };
}
