import type { IOcrStructuredLine, IOcrStructuredPageLayer, IOcrStructuredWord } from '@contracts/ocrStructuredPageLayer';

export interface ITableGridDecodedCell {
    readonly row: number;
    readonly col: number;
    readonly rowSpan: number;
    readonly colSpan: number;
    /** Normalized `[x1, y1, x2, y2]` inside the table crop `[0, 1]`. */
    readonly bbox: readonly [number, number, number, number];
}

export interface ITableGridAnalysis {
    readonly rows: number;
    readonly cols: number;
    readonly confidence: number;
    readonly rowCuts: readonly number[];
    readonly colCuts: readonly number[];
    readonly cells: readonly ITableGridDecodedCell[];
}

export interface ITableRegionAssignment {
    readonly tableId: number;
    /** Normalized `[x1, y1, x2, y2]` table bbox on the page `[0, 1]`. */
    readonly tableBbox: readonly [number, number, number, number];
    readonly grid: ITableGridAnalysis;
}

interface ICapturedTableWord {
    readonly word: IOcrStructuredWord;
    readonly lineDirection: 'ltr' | 'rtl';
    readonly textAngle?: number | undefined;
    readonly paragraphBreak?: boolean | undefined;
}

const MIN_TABLE_GRID_CONFIDENCE = 0.48;
/**
 * Share of a line's box that must lie inside a table region for the table to
 * own it. `PageLayoutNet` table boxes are quantized to its coarse role grid
 * (about two text lines per cell), so a region edge often cuts through the
 * prose line just above or below a table: lines of blocks the layout itself
 * classified as `table` join at half, any other line only when it lies inside.
 */
const TABLE_BLOCK_LINE_MIN_INSIDE = 0.5;
const OTHER_BLOCK_LINE_MIN_INSIDE = 0.9;

type TBox = readonly [number, number, number, number];
type TStructuredBlock = IOcrStructuredPageLayer['blocks'][number];

function boxIntersectionArea(a: TBox, b: TBox) {
    const w = Math.min(a[2], b[2]) - Math.max(a[0], b[0]);
    const h = Math.min(a[3], b[3]) - Math.max(a[1], b[1]);
    return w > 0 && h > 0 ? w * h : 0;
}

function boxArea(b: TBox) {
    return Math.max(0, b[2] - b[0]) * Math.max(0, b[3] - b[1]);
}

/** The share of `line` inside the pixel `tableBox` when the table owns the line, otherwise 0. */
function tableLineOverlap(block: TStructuredBlock, line: IOcrStructuredLine, tableBox: TBox) {
    const area = boxArea(line.bbox);
    if (area <= 0) {
        return 0;
    }
    const inside = boxIntersectionArea(line.bbox, tableBox) / area;
    const minInside = block.role === 'table' ? TABLE_BLOCK_LINE_MIN_INSIDE : OTHER_BLOCK_LINE_MIN_INSIDE;
    return inside >= minInside ? inside : 0;
}

/** Whether a word of a line the table owns falls inside the table's horizontal extent. */
function tableOwnsWord(word: IOcrStructuredWord, tableBox: TBox) {
    const cx = 0.5 * (word.bbox[0] + word.bbox[2]);
    return cx >= tableBox[0] && cx <= tableBox[2];
}

function tablePixelBox(layer: IOcrStructuredPageLayer, tableBbox: TBox): TBox {
    return [
        tableBbox[0] * layer.rasterWidthPx,
        tableBbox[1] * layer.rasterHeightPx,
        tableBbox[2] * layer.rasterWidthPx,
        tableBbox[3] * layer.rasterHeightPx,
    ];
}

/**
 * The recognized words a normalized table region owns: the words of the lines
 * it owns that lie within its horizontal extent. `TableGridNet` reads these
 * words, and `applyTableGridsToStructuredLayer` moves exactly these into cells.
 */
export function tableRegionWords(layer: IOcrStructuredPageLayer, tableBbox: TBox): IOcrStructuredWord[] {
    const box = tablePixelBox(layer, tableBbox);
    return layer.blocks.flatMap((block) =>
        block.lines.flatMap((line) =>
            tableLineOverlap(block, line, box) > 0 ? line.words.filter((word) => tableOwnsWord(word, box)) : [],
        ),
    );
}

function unionWordBoxes(words: readonly IOcrStructuredWord[]): [number, number, number, number] {
    let x1 = Infinity;
    let y1 = Infinity;
    let x2 = -Infinity;
    let y2 = -Infinity;
    for (const w of words) {
        x1 = Math.min(x1, w.bbox[0]);
        y1 = Math.min(y1, w.bbox[1]);
        x2 = Math.max(x2, w.bbox[2]);
        y2 = Math.max(y2, w.bbox[3]);
    }
    return [x1, y1, x2, y2];
}

/**
 * Rebuilds a line whose word list was trimmed, preserving its absolute baseline
 * position (`y = bottom + slope * (x - left) + intercept`) under the new box.
 */
function trimLineWithBaseline(line: IOcrStructuredLine, keptWords: IOcrStructuredWord[]): IOcrStructuredLine {
    const newBbox = unionWordBoxes(keptWords);
    const adjustedBaseline =
        line.baseline === undefined
            ? undefined
            : {
                  slope: line.baseline.slope,
                  intercept: line.baseline.intercept + (line.bbox[3] - newBbox[3]) + line.baseline.slope * (newBbox[0] - line.bbox[0]),
              };
    return {
        ...line,
        bbox: newBbox,
        ...(adjustedBaseline === undefined ? {} : { baseline: adjustedBaseline }),
        words: keptWords,
    };
}

/**
 * Assigns existing recognized OCR words inside detected table regions to their
 * `TableGridNet` cells (`role: 'table', tableCell: {tableId, row, col, rowSpan, colSpan}`).
 *
 * Safety invariants:
 * - A table takes exactly its `tableRegionWords`: whole lines, so a prose line
 *   the table box cuts through stays whole in its paragraph.
 * - Zero words are ever dropped: any table-region word that falls outside all
 *   decoded cells snaps to its nearest cell by center distance.
 * - Unchanged non-table lines keep their exact original box and baseline.
 * - Leading and trailing non-table runs within a block stay in original order
 *   around the emitted table cells.
 * - Source line `paragraphBreak` and `textAngle` metadata are preserved inside cells.
 * - Low-confidence grids (`confidence < MIN_TABLE_GRID_CONFIDENCE` or `< 2x2`)
 *   leave the table blocks untouched so DOCX falls back safely to plain lines.
 */
export function applyTableGridsToStructuredLayer(
    layer: IOcrStructuredPageLayer,
    tables: readonly ITableRegionAssignment[],
): IOcrStructuredPageLayer {
    const candidateTables = tables.filter(
        (t) => t.grid.confidence >= MIN_TABLE_GRID_CONFIDENCE && t.grid.rows >= 2 && t.grid.cols >= 2 && t.grid.cells.length > 0,
    );
    if (candidateTables.length === 0 || layer.blocks.length === 0) {
        return layer;
    }

    // Guard against turning a two-column continuous-prose block into a tall N×2
    // line-by-line grid table before removing any words from the layer's blocks.
    const validTables = candidateTables.filter((t) => {
        if (t.grid.cols !== 2 || t.grid.rows < 6) {
            return true;
        }
        if (t.grid.cells.some((c) => c.rowSpan > 1 || c.colSpan > 1)) {
            return true;
        }
        const [tx1, ty1, tx2, ty2] = tablePixelBox(layer, t.tableBbox);
        const tw = Math.max(1, tx2 - tx1);
        const th = Math.max(1, ty2 - ty1);
        const cellCounts = new Map<number, number>();
        for (const word of tableRegionWords(layer, t.tableBbox)) {
            const cx = (0.5 * (word.bbox[0] + word.bbox[2]) - tx1) / tw;
            const cy = (0.5 * (word.bbox[1] + word.bbox[3]) - ty1) / th;
            let bestCellIdx = 0;
            let bestScore = -Infinity;
            t.grid.cells.forEach((cell, ci) => {
                const [cx1, cy1, cx2, cy2] = cell.bbox;
                const inside = cx >= cx1 && cx <= cx2 && cy >= cy1 && cy <= cy2;
                const dx = cx < cx1 ? cx1 - cx : cx > cx2 ? cx - cx2 : 0;
                const dy = cy < cy1 ? cy1 - cy : cy > cy2 ? cy - cy2 : 0;
                const score = (inside ? 10 : 0) - Math.hypot(dx, dy);
                if (score > bestScore) {
                    bestScore = score;
                    bestCellIdx = ci;
                }
            });
            cellCounts.set(bestCellIdx, (cellCounts.get(bestCellIdx) ?? 0) + 1);
        }
        if (cellCounts.size < 10) {
            return true;
        }
        const counts = [...cellCounts.values()].sort((a, b) => a - b);
        const medianWordsPerCell = counts[Math.floor(counts.length / 2)] ?? 0;
        return medianWordsPerCell < 4;
    });
    if (validTables.length === 0) {
        return layer;
    }

    const tablePixelBoxes = validTables.map((t) => tablePixelBox(layer, t.tableBbox));

    // Split blocks into ordered runs of non-table lines and table insertion placeholders
    // so both leading prose and trailing captions stay in exact order around emitted cells.
    type TOrderedSlot =
        | { readonly kind: 'block'; readonly block: IOcrStructuredPageLayer['blocks'][number] }
        | { readonly kind: 'table'; readonly tableIndex: number };

    const orderedSlots: TOrderedSlot[] = [];
    const tableWordBuckets: ICapturedTableWord[][] = validTables.map(() => []);
    const tableSlotEmitted: boolean[] = validTables.map(() => false);

    for (const block of layer.blocks) {
        let pendingLines: IOcrStructuredLine[] = [];
        const flushPending = () => {
            if (pendingLines.length > 0) {
                orderedSlots.push({ kind: 'block', block: { ...block, lines: pendingLines } });
                pendingLines = [];
            }
        };

        for (const line of block.lines) {
            let ownerTable = -1;
            let bestOverlap = 0;
            for (let ti = 0; ti < validTables.length; ti += 1) {
                const overlap = tableLineOverlap(block, line, tablePixelBoxes[ti]!);
                if (overlap > bestOverlap) {
                    bestOverlap = overlap;
                    ownerTable = ti;
                }
            }
            const keptWords: IOcrStructuredWord[] = [];
            let carriedParagraphBreak = line.paragraphBreak === true;
            let captured = false;
            for (const word of line.words) {
                if (ownerTable !== -1 && tableOwnsWord(word, tablePixelBoxes[ownerTable]!)) {
                    captured = true;
                    tableWordBuckets[ownerTable]!.push({
                        word,
                        lineDirection: line.direction,
                        ...(line.textAngle === undefined ? {} : { textAngle: line.textAngle }),
                        ...(carriedParagraphBreak ? { paragraphBreak: true } : {}),
                    });
                    carriedParagraphBreak = false;
                } else {
                    keptWords.push(word);
                }
            }

            if (captured) {
                if (keptWords.length > 0) {
                    pendingLines.push(trimLineWithBaseline(line, keptWords));
                }
                if (!tableSlotEmitted[ownerTable]) {
                    flushPending();
                    orderedSlots.push({ kind: 'table', tableIndex: ownerTable });
                    tableSlotEmitted[ownerTable] = true;
                }
            } else {
                // Keep untouched non-table lines verbatim so box and baseline stay exact.
                pendingLines.push(line);
            }
        }
        flushPending();
    }

    const buildTableBlocks = (ti: number): IOcrStructuredPageLayer['blocks'][number][] => {
        const table = validTables[ti]!;
        const bucket = tableWordBuckets[ti]!;
        if (bucket.length === 0) {
            return [];
        }
        const [tx1, ty1, tx2, ty2] = tablePixelBoxes[ti]!;
        const tw = Math.max(1, tx2 - tx1);
        const th = Math.max(1, ty2 - ty1);

        const cellWordMap = new Map<number, ICapturedTableWord[]>();
        for (const item of bucket) {
            const cx = (0.5 * (item.word.bbox[0] + item.word.bbox[2]) - tx1) / tw;
            const cy = (0.5 * (item.word.bbox[1] + item.word.bbox[3]) - ty1) / th;
            let bestCellIdx = 0;
            let bestScore = -Infinity;
            table.grid.cells.forEach((cell, ci) => {
                const [cx1, cy1, cx2, cy2] = cell.bbox;
                const inside = cx >= cx1 && cx <= cx2 && cy >= cy1 && cy <= cy2;
                const dx = cx < cx1 ? cx1 - cx : cx > cx2 ? cx - cx2 : 0;
                const dy = cy < cy1 ? cy1 - cy : cy > cy2 ? cy - cy2 : 0;
                const score = (inside ? 10 : 0) - Math.hypot(dx, dy);
                if (score > bestScore) {
                    bestScore = score;
                    bestCellIdx = ci;
                }
            });
            const list = cellWordMap.get(bestCellIdx);
            if (list) {
                list.push(item);
            } else {
                cellWordMap.set(bestCellIdx, [item]);
            }
        }

        const sortedCells = table.grid.cells
            .map((cell, ci) => ({ cell, ci }))
            .sort((a, b) => a.cell.row - b.cell.row || a.cell.col - b.cell.col);

        const cellBlocks: IOcrStructuredPageLayer['blocks'][number][] = [];
        for (const { cell, ci } of sortedCells) {
            const items = cellWordMap.get(ci);
            if (!items || items.length === 0) {
                continue;
            }
            const sortedWords = [...items].sort((a, b) => a.word.bbox[1] - b.word.bbox[1] || a.word.bbox[0] - b.word.bbox[0]);
            const cellLines: IOcrStructuredLine[] = [];
            for (const entry of sortedWords) {
                const lastLine = cellLines.at(-1);
                const wCy = 0.5 * (entry.word.bbox[1] + entry.word.bbox[3]);
                const sameOrientation = (lastLine?.textAngle ?? 0) === (entry.textAngle ?? 0);
                if (lastLine && sameOrientation && entry.paragraphBreak !== true && wCy >= lastLine.bbox[1] && wCy <= lastLine.bbox[3]) {
                    lastLine.words.push(entry.word);
                    lastLine.bbox = unionWordBoxes(lastLine.words);
                } else {
                    const isNewParagraph = cellLines.length > 0 && entry.paragraphBreak === true;
                    cellLines.push({
                        bbox: [...entry.word.bbox],
                        direction: entry.lineDirection,
                        ...(entry.textAngle === undefined ? {} : { textAngle: entry.textAngle }),
                        ...(isNewParagraph ? { paragraphBreak: true } : {}),
                        words: [entry.word],
                    });
                }
            }
            for (const line of cellLines) {
                line.words.sort((a, b) => (line.direction === 'rtl' ? b.bbox[0] - a.bbox[0] : a.bbox[0] - b.bbox[0]));
            }
            cellBlocks.push({
                role: 'table',
                tableCell: {
                    tableId: table.tableId,
                    row: cell.row,
                    col: cell.col,
                    ...(cell.rowSpan > 1 ? { rowSpan: cell.rowSpan } : {}),
                    ...(cell.colSpan > 1 ? { colSpan: cell.colSpan } : {}),
                },
                lines: cellLines,
            });
        }
        return cellBlocks;
    };

    const assembledBlocks = orderedSlots.flatMap((slot) => (slot.kind === 'block' ? [slot.block] : buildTableBlocks(slot.tableIndex)));
    const finalBlocks = assembledBlocks.map((block, bIdx) => {
        const isLastBlock = bIdx === assembledBlocks.length - 1;
        return {
            ...block,
            lines: block.lines.map((line, lIdx) => {
                const isLastLine = isLastBlock && lIdx === block.lines.length - 1;
                return {
                    ...line,
                    words: line.words.map((word, wIdx) => ({
                        ...word,
                        spaceAfter: !(isLastLine && wIdx === line.words.length - 1),
                    })),
                };
            }),
        };
    });

    return {
        ...layer,
        blocks: finalBlocks,
    };
}
