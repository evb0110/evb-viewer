import type {IPdfjsRawMarkedContentItem, IPdfjsRawTextItem} from '@pdf-core/pdfjsPageText';

export interface IPdfjsStructTreeContentNode {
    readonly type: string;
    readonly id?: string | undefined;
}

export interface IPdfjsStructTreeElementNode {
    readonly role?: string | undefined;
    readonly children?: ReadonlyArray<IPdfjsStructTreeElementNode | IPdfjsStructTreeContentNode> | undefined;
}

export type TPdfjsStructTreeNode = IPdfjsStructTreeElementNode | IPdfjsStructTreeContentNode;

export interface ICatalogOrderEntry {
    readonly raw: IPdfjsRawTextItem;
    readonly mcids?: readonly string[] | undefined;
}

export interface ICatalogRowSummary {
    readonly items: readonly ICatalogOrderEntry[];
    readonly cells: ReadonlyArray<readonly ICatalogOrderEntry[]>;
    readonly starts: readonly number[];
    readonly ends: readonly number[];
    readonly cuts: ReadonlyArray<readonly [number, number]>;
    readonly cellWordCounts: readonly number[];
    readonly y: number;
    readonly h: number;
}

export interface IAdmittedCatalogColumnBand {
    readonly rows: readonly ICatalogRowSummary[];
    readonly columnCount: number;
}

export interface ICatalogBandRowBounds {
    readonly y: number;
    readonly h: number;
    readonly starts: readonly number[];
    readonly ends: readonly number[];
    readonly cellMcids?: ReadonlyArray<readonly string[] | undefined>;
}

export interface ICompactCatalogBand {
    readonly rows: readonly ICatalogBandRowBounds[];
    readonly columnCount: number;
    readonly hasInlineMcids: boolean;
}

export interface IPdfjsTableTextSpan {
    readonly y: number;
    readonly xMin: number;
    readonly xMax: number;
    readonly tableId: number;
}

export interface ITaggedTableBandCoverageTracker {
    readonly hasInlineMcids: boolean;
    checkInlineMcids(): boolean;
    observeSpan(y: number, xMin: number, xMax: number, tableIds: readonly number[]): boolean;
    isVetoed(): boolean;
}

const ROW_BASELINE_TOLERANCE_EM = 0.55;
const GUTTER_MIN_EM = 2;
const BACKWARD_X_TOLERANCE_EM = 1 / 8;
const ROTATION_TOLERANCE_EM = 0.01;
const BAND_MAX_ROW_STEP_EM = 2.5;
const BAND_MIN_ROWS = 3;
const PROSE_MIN_WORDS_PER_CELL = 4;
const PROSE_MIN_ROW_RATIO = 0.75;
// Bounds per-row and per-band buffering so pathological 100k-item pages
// stay inside strict 48/8 MiB V8 worker limits while keeping multi-column
// prose bands intact.
const MAX_CANDIDATE_ROW_ITEMS = 2048;
const MAX_CANDIDATE_BAND_ITEMS = 4096;

function isInkItem(item: IPdfjsRawTextItem): boolean {
    return item.str.trim().length > 0;
}

function hasValidTransform(item: IPdfjsRawTextItem): item is IPdfjsRawTextItem & {readonly transform: readonly number[]} {
    return (
        item.transform !== undefined &&
        item.transform.length >= 6 &&
        Number.isFinite(item.transform[0]) &&
        Number.isFinite(item.transform[1]) &&
        Number.isFinite(item.transform[2]) &&
        Number.isFinite(item.transform[3]) &&
        Number.isFinite(item.transform[4]) &&
        Number.isFinite(item.transform[5])
    );
}

function countWordsInCell(cell: readonly ICatalogOrderEntry[]): number {
    let combined = '';
    for (const entry of cell) {
        combined += entry.raw.str;
    }
    const trimmed = combined.trim();
    if (trimmed.length === 0) {
        return 0;
    }
    return trimmed.split(/\s+/u).length;
}

/**
 * Summarizes one horizontal row of catalog text items for column-band
 * detection. Returns `null` when the row is whitespace-only, non-horizontal,
 * reflected, vertical, rotated, or moves backward in X so those runs always
 * keep their incoming order.
 */
export function summarizeHorizontalCatalogRow(entries: readonly ICatalogOrderEntry[]): ICatalogRowSummary | null {
    let firstInkIndex = -1;
    for (let index = 0; index < entries.length; index += 1) {
        if (isInkItem(entries[index]!.raw)) {
            firstInkIndex = index;
            break;
        }
    }
    if (firstInkIndex < 0) {
        return null;
    }

    const firstInk = entries[firstInkIndex]!.raw;
    if (!hasValidTransform(firstInk) || firstInk.width === undefined || !Number.isFinite(firstInk.width)) {
        return null;
    }
    const h = Math.abs(firstInk.transform[3]!);
    if (!Number.isFinite(h) || h <= 0) {
        return null;
    }

    for (let index = firstInkIndex; index < entries.length; index += 1) {
        const raw = entries[index]!.raw;
        if (!isInkItem(raw)) {
            continue;
        }
        if (!hasValidTransform(raw) || raw.width === undefined || !Number.isFinite(raw.width)) {
            return null;
        }
        const dir = raw.dir ?? 'ltr';
        const allowedDir = dir === 'ltr' || (raw.actualText === true && dir === 'rtl');
        if (
            !allowedDir ||
            raw.transform[0]! <= 0 ||
            raw.transform[3]! <= 0 ||
            Math.abs(raw.transform[1]!) + Math.abs(raw.transform[2]!) > ROTATION_TOLERANCE_EM * h
        ) {
            return null;
        }
    }

    const cells: ICatalogOrderEntry[][] = [[entries[firstInkIndex]!]];
    const starts: number[] = [firstInk.transform[4]!];
    const ends: number[] = [firstInk.transform[4]! + firstInk.width];
    const cuts: Array<[number, number]> = [];
    let prev = firstInk;
    let pendingWhitespace: ICatalogOrderEntry[] = [];

    for (let index = firstInkIndex + 1; index < entries.length; index += 1) {
        const entry = entries[index]!;
        const raw = entry.raw;
        if (!isInkItem(raw)) {
            pendingWhitespace.push(entry);
            continue;
        }
        if (!hasValidTransform(raw) || raw.width === undefined) {
            return null;
        }
        const left = prev.transform[4]! + prev.width!;
        const right = raw.transform[4]!;
        if (right < prev.transform[4]! - h * BACKWARD_X_TOLERANCE_EM) {
            return null;
        }
        if (right - left >= GUTTER_MIN_EM * h) {
            cells.push([]);
            starts.push(right);
            ends.push(right + raw.width);
            cuts.push([left, right]);
        } else {
            const activeCell = cells[cells.length - 1]!;
            if (pendingWhitespace.length > 0) {
                activeCell.push(...pendingWhitespace);
            }
            ends[ends.length - 1] = Math.max(ends[ends.length - 1]!, right + raw.width);
        }
        cells[cells.length - 1]!.push(entry);
        prev = raw;
        pendingWhitespace = [];
    }

    const cellWordCounts = cells.map(countWordsInCell);
    return {
        items: entries,
        cells,
        starts,
        ends,
        cuts,
        cellWordCounts,
        y: firstInk.transform[5]!,
        h,
    };
}

function computeOverlapCuts(
    cuts: ReadonlyArray<readonly [number, number]>,
    row: ICatalogRowSummary,
    firstH: number,
): Array<[number, number]> | null {
    const minGutter = GUTTER_MIN_EM * firstH;
    const overlap: Array<[number, number]> = [];
    for (let index = 0; index < cuts.length; index += 1) {
        const left = Math.max(cuts[index]![0], row.cuts[index]![0]);
        const right = Math.min(cuts[index]![1], row.cuts[index]![1]);
        if (right - left < minGutter) {
            return null;
        }
        overlap.push([left, right]);
    }
    return overlap;
}

function rowExtendsBand(
    first: ICatalogRowSummary,
    last: ICatalogRowSummary,
    cuts: ReadonlyArray<readonly [number, number]>,
    candidate: ICatalogRowSummary,
): Array<[number, number]> | null {
    if (candidate.cells.length !== first.cells.length) {
        return null;
    }
    if (!(last.y > candidate.y && last.y - candidate.y <= BAND_MAX_ROW_STEP_EM * first.h)) {
        return null;
    }
    for (let col = 0; col < first.starts.length; col += 1) {
        if (Math.abs(candidate.starts[col]! - first.starts[col]!) > first.h) {
            return null;
        }
    }
    return computeOverlapCuts(cuts, candidate, first.h);
}

function isAdmittedProseBand(rows: readonly ICatalogRowSummary[], columnProseCounts: readonly number[]): boolean {
    if (rows.length < BAND_MIN_ROWS) {
        return false;
    }
    const minProseRows = Math.ceil(rows.length * PROSE_MIN_ROW_RATIO);
    for (const count of columnProseCounts) {
        if (count < minProseRows) {
            return false;
        }
    }
    return true;
}

/**
 * Collects all marked-content IDs (`{type: 'content', id}`) that descend from
 * each `Table` structure element in a PDF.js `StructTreeNode`, mapping every
 * MCID to its owning `Table` identity so coverage checks distinguish separate
 * `Table` elements (e.g. a single-column tagged table beside untagged prose).
 */
export function collectStructTreeTableMcids(root: unknown): Map<string, number> {
    const mcids = new Map<string, number>();
    if (!root || typeof root !== 'object') {
        return mcids;
    }
    let nextTableId = 0;
    const stack: Array<{node: TPdfjsStructTreeNode; tableId: number | null}> = [{node: root as TPdfjsStructTreeNode, tableId: null}];
    while (stack.length > 0) {
        const current = stack.pop()!;
        const node = current.node;
        if ('type' in node && node.type === 'content') {
            if (current.tableId !== null && typeof node.id === 'string' && node.id.length > 0 && !mcids.has(node.id)) {
                mcids.set(node.id, current.tableId);
            }
            continue;
        }
        if ('children' in node && Array.isArray(node.children)) {
            const nextId = current.tableId !== null ? current.tableId : node.role === 'Table' ? nextTableId++ : null;
            for (let index = node.children.length - 1; index >= 0; index -= 1) {
                const child = node.children[index];
                if (child && typeof child === 'object') {
                    stack.push({node: child, tableId: nextId});
                }
            }
        }
    }
    return mcids;
}

/**
 * Extracts compact per-row geometry and optional inline MCIDs from an admitted
 * column band so deferred D12 veto checks retain no raw PDF.js text items.
 */
export function compactCatalogColumnBand(band: IAdmittedCatalogColumnBand): ICompactCatalogBand {
    let hasInlineMcids = false;
    for (const row of band.rows) {
        if (row.items.some((entry) => entry.mcids !== undefined && entry.mcids.length > 0)) {
            hasInlineMcids = true;
            break;
        }
    }

    const rows: ICatalogBandRowBounds[] = band.rows.map((row) => {
        if (!hasInlineMcids) {
            return {
                y: row.y,
                h: row.h,
                starts: row.starts,
                ends: row.ends,
            };
        }
        const cellMcids = row.cells.map((cell) => {
            let unique: Set<string> | undefined;
            for (const entry of cell) {
                if (entry.mcids !== undefined) {
                    for (const id of entry.mcids) {
                        unique ??= new Set<string>();
                        unique.add(id);
                    }
                }
            }
            return unique === undefined ? undefined : Array.from(unique);
        });
        return {
            y: row.y,
            h: row.h,
            starts: row.starts,
            ends: row.ends,
            cellMcids,
        };
    });

    return {
        rows,
        columnCount: band.columnCount,
        hasInlineMcids,
    };
}

/**
 * Creates a bounded per-band D12 tagged-table coverage tracker. A band is
 * vetoed only when a single `Table` identity spans at least two distinct
 * columns of the band and covers at least half of the band's cells.
 *
 * State is strictly bounded by the cells of the admitted band (at most
 * `MAX_CANDIDATE_BAND_ITEMS`); unrelated spans are discarded immediately in
 * O(1) via bounding-box rejection without retaining a whole-page span array.
 */
export function createTaggedTableBandCoverageTracker(
    band: ICompactCatalogBand,
    tableMcids: ReadonlyMap<string, number>,
): ITaggedTableBandCoverageTracker {
    const colCount = band.columnCount;
    const totalCells = band.rows.length * colCount;
    let bandMinY = Number.POSITIVE_INFINITY;
    let bandMaxY = Number.NEGATIVE_INFINITY;
    let bandMinX = Number.POSITIVE_INFINITY;
    let bandMaxX = Number.NEGATIVE_INFINITY;
    for (const row of band.rows) {
        const yTol = row.h * ROW_BASELINE_TOLERANCE_EM;
        const xTol = row.h * 0.25;
        if (row.y - yTol < bandMinY) {
            bandMinY = row.y - yTol;
        }
        if (row.y + yTol > bandMaxY) {
            bandMaxY = row.y + yTol;
        }
        for (let col = 0; col < row.starts.length; col += 1) {
            const start = row.starts[col]! - xTol;
            const end = row.ends[col]! + xTol;
            if (start < bandMinX) {
                bandMinX = start;
            }
            if (end > bandMaxX) {
                bandMaxX = end;
            }
        }
    }

    const tableStats = new Map<number, {coveredCells: number; coveredColumns: Set<number>; cellKeys: Set<number>}>();
    let vetoed = false;

    const recordCellHit = (tableId: number, rowIndex: number, colIndex: number) => {
        if (vetoed || totalCells <= 0) {
            return;
        }
        let stats = tableStats.get(tableId);
        if (stats === undefined) {
            stats = {
                coveredCells: 0,
                coveredColumns: new Set<number>(),
                cellKeys: new Set<number>(),
            };
            tableStats.set(tableId, stats);
        }
        const cellKey = rowIndex * colCount + colIndex;
        if (stats.cellKeys.has(cellKey)) {
            return;
        }
        stats.cellKeys.add(cellKey);
        stats.coveredCells += 1;
        stats.coveredColumns.add(colIndex);
        if (stats.coveredColumns.size >= 2 && stats.coveredCells * 2 >= totalCells) {
            vetoed = true;
        }
    };

    return {
        hasInlineMcids: band.hasInlineMcids,
        checkInlineMcids() {
            if (vetoed || tableMcids.size === 0 || !band.hasInlineMcids) {
                return vetoed;
            }
            for (let rowIndex = 0; rowIndex < band.rows.length; rowIndex += 1) {
                const cellMcids = band.rows[rowIndex]!.cellMcids;
                if (cellMcids === undefined) {
                    continue;
                }
                for (let colIndex = 0; colIndex < cellMcids.length; colIndex += 1) {
                    const ids = cellMcids[colIndex];
                    if (ids === undefined) {
                        continue;
                    }
                    for (const id of ids) {
                        const tableId = tableMcids.get(id);
                        if (tableId !== undefined) {
                            recordCellHit(tableId, rowIndex, colIndex);
                            if (vetoed) {
                                return true;
                            }
                        }
                    }
                }
            }
            return vetoed;
        },
        observeSpan(y, xMin, xMax, tableIds) {
            if (vetoed || tableIds.length === 0 || y < bandMinY || y > bandMaxY || xMax < bandMinX || xMin > bandMaxX) {
                return vetoed;
            }
            for (let rowIndex = 0; rowIndex < band.rows.length; rowIndex += 1) {
                const row = band.rows[rowIndex]!;
                const yTol = row.h * ROW_BASELINE_TOLERANCE_EM;
                if (Math.abs(y - row.y) > yTol) {
                    continue;
                }
                const xTol = row.h * 0.25;
                for (let colIndex = 0; colIndex < row.starts.length; colIndex += 1) {
                    if (xMax >= row.starts[colIndex]! - xTol && xMin <= row.ends[colIndex]! + xTol) {
                        for (const tableId of tableIds) {
                            recordCellHit(tableId, rowIndex, colIndex);
                            if (vetoed) {
                                return true;
                            }
                        }
                    }
                }
            }
            return vetoed;
        },
        isVetoed() {
            return vetoed;
        },
    };
}

/**
 * Checks whether an admitted column band is covered across multiple columns by
 * a single tagged `Table`, using inline marked-content IDs and/or geometric
 * spans tagged with their owning `Table` identity.
 */
export function isBandCoveredByTaggedTable(
    band: IAdmittedCatalogColumnBand,
    tableMcids: ReadonlyMap<string, number>,
    tableSpans?: readonly IPdfjsTableTextSpan[],
): boolean {
    if (tableMcids.size === 0) {
        return false;
    }
    const tracker = createTaggedTableBandCoverageTracker(compactCatalogColumnBand(band), tableMcids);
    if (tracker.checkInlineMcids()) {
        return true;
    }
    if (tableSpans !== undefined) {
        const singleTableId = [0];
        for (const span of tableSpans) {
            singleTableId[0] = span.tableId;
            if (tracker.observeSpan(span.y, span.xMin, span.xMax, singleTableId)) {
                return true;
            }
        }
    }
    return tracker.isVetoed();
}

export function collectBandItemsInColumnOrder(band: IAdmittedCatalogColumnBand): IPdfjsRawTextItem[] {
    const ordered: IPdfjsRawTextItem[] = [];
    for (let col = 0; col < band.columnCount; col += 1) {
        for (const row of band.rows) {
            const cell = row.cells[col]!;
            for (let index = 0; index < cell.length - 1; index += 1) {
                ordered.push(cell[index]!.raw);
            }
            const last = cell[cell.length - 1]!.raw;
            ordered.push(last.hasEOL ? last : {...last, hasEOL: true});
        }
    }
    return ordered;
}

export function collectBandItemsInRowOrder(band: IAdmittedCatalogColumnBand): IPdfjsRawTextItem[] {
    const ordered: IPdfjsRawTextItem[] = [];
    for (const row of band.rows) {
        for (const entry of row.items) {
            ordered.push(entry.raw);
        }
    }
    return ordered;
}

/**
 * Updates a marked-content ID stack from a `TextMarkedContent` item.
 */
export function applyMarkedContentMarker(stack: Array<string | null>, item: IPdfjsRawMarkedContentItem): void {
    if (item.type === 'beginMarkedContentProps') {
        stack.push(typeof item.id === 'string' && item.id.length > 0 ? item.id : null);
    } else if (item.type === 'beginMarkedContent') {
        stack.push(null);
    } else if (item.type === 'endMarkedContent' && stack.length > 0) {
        stack.pop();
    }
}

export function activeMarkedContentIds(stack: ReadonlyArray<string | null>): string[] | undefined {
    let ids: string[] | undefined;
    for (const id of stack) {
        if (id !== null) {
            ids ??= [];
            ids.push(id);
        }
    }
    return ids;
}

export interface ICatalogReadingOrderController {
    pushItem(raw: IPdfjsRawTextItem, mcids?: readonly string[]): void;
    finish(): void;
}

/**
 * Single-scan, synchronous, memory-bounded catalog reading-order controller.
 *
 * Groups consecutive horizontal rows, caches each row's summary once, detects
 * multi-column prose bands (at least 3 downward rows, equal cell count,
 * aligned starts within 1 em, common clear gutter >= 2 em, baseline step
 * <= 2.5 em, and >= 4 words per column on >= 75% of rows), and passes each
 * admitted band to `emitAdmittedBand` so the caller can defer D12 tagged-table
 * veto checks until after the primary stream passes output-budget checks.
 */
export function createCatalogReadingOrderController(options: {
    emitItem: (item: IPdfjsRawTextItem) => void;
    emitAdmittedBand: (band: IAdmittedCatalogColumnBand) => void;
}): ICatalogReadingOrderController {
    const {emitItem, emitAdmittedBand} = options;

    let currentRow: ICatalogOrderEntry[] = [];
    let currentRowY: number | null = null;
    let currentRowH = 1;
    let currentRowOverflowed = false;

    const pendingRows: ICatalogRowSummary[] = [];
    let pendingItemCount = 0;
    let pendingCuts: Array<[number, number]> = [];
    let pendingColumnProseCounts: number[] = [];

    const emitRowEntries = (entries: readonly ICatalogOrderEntry[]) => {
        for (const entry of entries) {
            emitItem(entry.raw);
        }
    };

    const resetPending = () => {
        pendingRows.length = 0;
        pendingItemCount = 0;
        pendingCuts = [];
        pendingColumnProseCounts = [];
    };

    const rebuildPendingStateFromPrefix = () => {
        if (pendingRows.length === 0) {
            resetPending();
            return;
        }
        const first = pendingRows[0]!;
        let cuts: Array<[number, number]> = first.cuts.map(([left, right]) => [left, right]);
        const proseCounts = first.cellWordCounts.map((words) => (words >= PROSE_MIN_WORDS_PER_CELL ? 1 : 0));
        let itemCount = first.items.length;
        let validLength = 1;
        for (let index = 1; index < pendingRows.length; index += 1) {
            const candidate = pendingRows[index]!;
            const nextCuts = rowExtendsBand(first, pendingRows[index - 1]!, cuts, candidate);
            if (nextCuts === null) {
                break;
            }
            cuts = nextCuts;
            for (let col = 0; col < proseCounts.length; col += 1) {
                if (candidate.cellWordCounts[col]! >= PROSE_MIN_WORDS_PER_CELL) {
                    proseCounts[col]! += 1;
                }
            }
            itemCount += candidate.items.length;
            validLength += 1;
        }
        // Only the valid prefix belongs to the active chain; keep tail rows in
        // `pendingRows` only if they will be flushed immediately by caller.
        if (validLength === pendingRows.length) {
            pendingCuts = cuts;
            pendingColumnProseCounts = proseCounts;
            pendingItemCount = itemCount;
        }
    };

    const resolvePendingQueue = () => {
        while (pendingRows.length > 0) {
            const first = pendingRows[0]!;
            let cuts: Array<[number, number]> = first.cuts.map(([left, right]) => [left, right]);
            const proseCounts = first.cellWordCounts.map((words) => (words >= PROSE_MIN_WORDS_PER_CELL ? 1 : 0));
            let matchLength = 1;
            for (let index = 1; index < pendingRows.length; index += 1) {
                const candidate = pendingRows[index]!;
                const nextCuts = rowExtendsBand(first, pendingRows[index - 1]!, cuts, candidate);
                if (nextCuts === null) {
                    break;
                }
                cuts = nextCuts;
                for (let col = 0; col < proseCounts.length; col += 1) {
                    if (candidate.cellWordCounts[col]! >= PROSE_MIN_WORDS_PER_CELL) {
                        proseCounts[col]! += 1;
                    }
                }
                matchLength += 1;
            }

            const matchedRows = pendingRows.slice(0, matchLength);
            if (isAdmittedProseBand(matchedRows, proseCounts)) {
                emitAdmittedBand({
                    rows: matchedRows,
                    columnCount: first.cells.length,
                });
                pendingRows.splice(0, matchLength);
            } else {
                emitRowEntries(first.items);
                pendingRows.shift();
            }
        }
        resetPending();
    };

    const flushPendingRows = () => {
        if (pendingRows.length === 0) {
            return;
        }
        // Fast path: if no column has at least BAND_MIN_ROWS prose rows across
        // the entire pending run, no sub-band can be admitted; emit linearly.
        if (pendingRows.length < BAND_MIN_ROWS || pendingColumnProseCounts.some((count) => count < BAND_MIN_ROWS)) {
            for (const row of pendingRows) {
                emitRowEntries(row.items);
            }
            resetPending();
            return;
        }
        resolvePendingQueue();
    };

    const startPendingWith = (summary: ICatalogRowSummary) => {
        pendingRows.push(summary);
        pendingItemCount = summary.items.length;
        pendingCuts = summary.cuts.map(([left, right]) => [left, right]);
        pendingColumnProseCounts = summary.cellWordCounts.map((words) => (words >= PROSE_MIN_WORDS_PER_CELL ? 1 : 0));
    };

    const pushCandidateRow = (summary: ICatalogRowSummary) => {
        if (pendingRows.length === 0) {
            startPendingWith(summary);
            return;
        }

        const first = pendingRows[0]!;
        const last = pendingRows[pendingRows.length - 1]!;
        const nextCuts = rowExtendsBand(first, last, pendingCuts, summary);
        if (nextCuts !== null) {
            pendingRows.push(summary);
            pendingItemCount += summary.items.length;
            pendingCuts = nextCuts;
            for (let col = 0; col < pendingColumnProseCounts.length; col += 1) {
                if (summary.cellWordCounts[col]! >= PROSE_MIN_WORDS_PER_CELL) {
                    pendingColumnProseCounts[col]! += 1;
                }
            }
            if (pendingItemCount >= MAX_CANDIDATE_BAND_ITEMS) {
                flushPendingRows();
            }
            return;
        }

        // `summary` did not extend the chain starting at `pendingRows[0]`.
        // First check if `pendingRows` itself is an admitted prose band; if so,
        // flush it cleanly and start a fresh chain at `summary`.
        if (isAdmittedProseBand(pendingRows, pendingColumnProseCounts)) {
            const matchedRows = pendingRows.slice();
            emitAdmittedBand({
                rows: matchedRows,
                columnCount: first.cells.length,
            });
            resetPending();
            startPendingWith(summary);
            return;
        }

        // Otherwise check if `summary` extends any suffix `pendingRows[k..]`.
        // If not, flush all of `pendingRows` through `flushPendingRows()` so
        // any admitted inner suffix band (e.g. prose rows after short headers)
        // is still detected before starting a new chain at `summary`.
        let matchSuffixStart = -1;
        for (let k = 1; k < pendingRows.length; k += 1) {
            const suffixFirst = pendingRows[k]!;
            let suffixCuts: Array<[number, number]> | null = suffixFirst.cuts.map(([left, right]) => [left, right]);
            for (let index = k + 1; index < pendingRows.length && suffixCuts !== null; index += 1) {
                suffixCuts = rowExtendsBand(suffixFirst, pendingRows[index - 1]!, suffixCuts, pendingRows[index]!);
            }
            if (suffixCuts !== null && rowExtendsBand(suffixFirst, pendingRows[pendingRows.length - 1]!, suffixCuts, summary) !== null) {
                matchSuffixStart = k;
                break;
            }
        }

        if (matchSuffixStart < 0) {
            flushPendingRows();
            startPendingWith(summary);
            return;
        }

        for (let index = 0; index < matchSuffixStart; index += 1) {
            emitRowEntries(pendingRows[index]!.items);
        }
        pendingRows.splice(0, matchSuffixStart);
        pendingRows.push(summary);
        rebuildPendingStateFromPrefix();
        if (pendingItemCount >= MAX_CANDIDATE_BAND_ITEMS) {
            flushPendingRows();
        }
    };

    const finishCurrentRow = () => {
        if (currentRow.length === 0) {
            return;
        }
        const entries = currentRow;
        currentRow = [];
        currentRowY = null;
        currentRowH = 1;

        const summary = summarizeHorizontalCatalogRow(entries);
        if (summary === null || summary.cells.length < 2) {
            flushPendingRows();
            emitRowEntries(entries);
            return;
        }
        pushCandidateRow(summary);
    };

    return {
        pushItem(raw, mcids) {
            if (isInkItem(raw) && hasValidTransform(raw)) {
                const ny = raw.transform[5]!;
                const nh = Math.abs(raw.transform[3]!);
                if (currentRowY !== null && Math.abs(ny - currentRowY) > Math.min(currentRowH, nh) * ROW_BASELINE_TOLERANCE_EM) {
                    finishCurrentRow();
                    currentRowOverflowed = false;
                }
                currentRowY = ny;
                currentRowH = nh;
            }
            if (currentRowOverflowed) {
                emitItem(raw);
                return;
            }
            currentRow.push(mcids && mcids.length > 0 ? {raw, mcids} : {raw});
            if (currentRow.length >= MAX_CANDIDATE_ROW_ITEMS) {
                flushPendingRows();
                emitRowEntries(currentRow);
                currentRow.length = 0;
                currentRowOverflowed = true;
            }
        },
        finish() {
            finishCurrentRow();
            flushPendingRows();
        },
    };
}
