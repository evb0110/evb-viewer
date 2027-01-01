import type {
    IDocumentTextPageLayout,
    IDocumentTextRegion,
    IDocumentTextTableCell,
    TDocumentTextDirection,
    TDocumentTextRegionKind,
} from '@contracts/documentTextCatalog';
import {
    OCR_MAX_TABLE_COLS,
    OCR_MAX_TABLE_ROWS,
    type IOcrTableCellLocation,
    type TOcrBlockRole,
    type TOcrHeadingLevel,
} from '@contracts/ocrStructuredPageLayer';
import type { IPdfOcrLayerLine } from '@contracts/pdfOcrTextVisibility';

// Letters by Unicode bidi class, as desktop reads them: R and AL, and L. A few
// modifier letters are neutral, as are digits and marks.
export const RTL_STRONG_CHARACTER_RE = /(?=\p{L})[\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF\u{10800}-\u{10FFF}\u{1E800}-\u{1EFFF}]/u;
export const LTR_STRONG_CHARACTER_RE =
    /(?=\p{L})[^\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF\u{10800}-\u{10FFF}\u{1E800}-\u{1EFFF}\u02B9\u02BA\u02C6-\u02CF\u02EC\u0374\u2E2F\uA67F\uA717-\uA71F\uA788]/u;

/** The direction of the first strongly directional letter of `text`, or null when it has none. */
export function strongTextDirection(text: string): TDocumentTextDirection | null {
    const firstRtl = text.search(RTL_STRONG_CHARACTER_RE);
    const firstLtr = text.search(LTR_STRONG_CHARACTER_RE);
    if (firstRtl === -1 && firstLtr === -1) {
        return null;
    }
    return firstLtr === -1 || (firstRtl !== -1 && firstRtl < firstLtr) ? 'rtl' : 'ltr';
}

/** A layer line with its extent across the page, whichever way it reads. */
interface ILine {
    readonly block: number;
    readonly text: string;
    readonly low: number;
    readonly high: number;
    readonly baseline: number;
    readonly size: number;
    readonly direction: TDocumentTextDirection;
    readonly role?: TOcrBlockRole;
    readonly headingLevel?: TOcrHeadingLevel;
    readonly paragraphBreak?: boolean;
    readonly tableCell?: IOcrTableCellLocation;
}

interface IBlock {
    lines: ILine[];
    low: number;
    high: number;
    top: number;
    bottom: number;
    role?: TOcrBlockRole;
    headingLevel?: TOcrHeadingLevel;
    tableCell?: IOcrTableCellLocation;
}

const SIDES = ['left', 'right'] as const;
type TSide = (typeof SIDES)[number];

// A block narrower than this share of the page's text is a margin note or the
// edge of a facing page, not a column.
const ASIDE_MAX_WIDTH_SHARE = 0.1;
// A column block may reach this share of the text width past the gutter.
const GUTTER_SLACK_SHARE = 0.05;
// Text across the gutter, like a title, holds at least this many letters;
// fewer are specks and page edges Tesseract read as a line.
const FULL_WIDTH_MIN_LETTERS = 12;
const EXTENT_MIN_LINES = 3;
// A line starts a paragraph when it is indented by this share of its font
// size, or follows a line that stops this many font sizes short.
const INDENT_SHARE = 0.6;
const SHORT_LINE_SHARE = 2.5;
// Scans are skewed, so a line is measured against this many lines around it.
const NEIGHBOURHOOD = 4;
// Heuristic heading size ratios over page body median font size for untagged layers.
const HEADING_MIN_SIZE_RATIO = 1.3;
const HEADING_LEVEL1_SIZE_RATIO = 1.6;
const HEADING_MAX_LINES = 2;

/**
 * The writer mirrors the text matrix of a right-to-left word and puts its
 * origin at the word's right edge, so a line set right to left starts right
 * of where it ends. A one-word line has no extent and reads as its letters do.
 */
function lineOf(line: IPdfOcrLayerLine): ILine {
    return {
        block: line.block,
        text: line.text,
        low: Math.min(line.left, line.right),
        high: Math.max(line.left, line.right),
        baseline: line.baseline,
        size: line.size,
        direction: line.left === line.right ? (strongTextDirection(line.text) ?? 'ltr') : line.left > line.right ? 'rtl' : 'ltr',
        ...(line.role === undefined ? {} : { role: line.role }),
        ...(line.headingLevel === undefined ? {} : { headingLevel: line.headingLevel }),
        ...(line.paragraphBreak === undefined ? {} : { paragraphBreak: line.paragraphBreak }),
        ...(line.tableCell === undefined ? {} : { tableCell: line.tableCell }),
    };
}

// Older layers may store the right end of the running title at the
// beginning of a body column. Only lift a separated first line aligned
// with a tagged header. Keep the original PDF word stream untouched.
function withRunningTitle(lines: ILine[]) {
    const header = lines.find((line) => line.role === 'header');
    if (!header) {
        return lines;
    }
    const parts = lines.filter((line, index) => {
        if (Math.abs(line.baseline - header.baseline) > Math.min(line.size, header.size) / 2) {
            return false;
        }
        if (line.role === 'header') {
            return true;
        }
        const next = lines[index + 1];
        return (
            line.role === 'body' &&
            lines[index - 1]?.block !== line.block &&
            next?.block === line.block &&
            line.baseline - next.baseline >= 2 * next.size
        );
    });
    if (parts.length < 2) {
        return lines;
    }
    const rtl = strongTextDirection(parts.map((part) => part.text).join(' ')) === 'rtl';
    parts.sort((a, b) => (rtl ? b.low - a.low : a.low - b.low));
    const title: ILine = {
        ...header,
        direction: rtl ? 'rtl' : 'ltr',
        text: parts.map((part) => part.text).join(' '),
        low: Math.min(...parts.map((part) => part.low)),
        high: Math.max(...parts.map((part) => part.high)),
    };
    const fragments = new Set(parts);
    return lines.flatMap((line) => (line === header ? [title] : fragments.has(line) ? [] : [line]));
}

function blocksOf(lines: readonly IPdfOcrLayerLine[]) {
    const blocks: IBlock[] = [];
    for (const line of withRunningTitle(lines.map(lineOf))) {
        const last = blocks.at(-1);
        if (last && last.lines[0]!.block === line.block) {
            last.lines.push(line);
            last.low = Math.min(last.low, line.low);
            last.high = Math.max(last.high, line.high);
            last.top = Math.max(last.top, line.baseline);
            last.bottom = Math.min(last.bottom, line.baseline);
        } else {
            blocks.push({
                lines: [line],
                low: line.low,
                high: line.high,
                top: line.baseline,
                bottom: line.baseline,
                ...(line.role === undefined ? {} : { role: line.role }),
                ...(line.headingLevel === undefined ? {} : { headingLevel: line.headingLevel }),
                ...(line.tableCell === undefined ? {} : { tableCell: line.tableCell }),
            });
        }
    }
    return blocks;
}

function lettersOf(text: string) {
    return text.match(/\p{L}/gu)?.length ?? 0;
}

function letterCount(block: IBlock) {
    return block.lines.reduce((count, line) => count + lettersOf(line.text), 0);
}

/** How most of the blocks' letters read. */
function directionOf(blocks: readonly IBlock[]): TDocumentTextDirection {
    const balance = blocks
        .flatMap((block) => block.lines)
        .reduce((sum, line) => sum + (line.direction === 'rtl' ? 1 : -1) * lettersOf(line.text), 0);
    return balance > 0 ? 'rtl' : 'ltr';
}

function median(values: number[]) {
    const sorted = [...values].sort((a, b) => a - b);
    return sorted[Math.floor(sorted.length / 2)]!;
}

function blockMedianSize(block: IBlock) {
    return median(block.lines.map((line) => line.size));
}

function estimateBodyFontSize(blocks: readonly IBlock[]): number | null {
    const bodyCandidates = blocks.filter((block) => (block.role === undefined || block.role === 'body') && block.lines.length >= 2);
    const pool =
        bodyCandidates.length > 0
            ? bodyCandidates.flatMap((block) => block.lines.map((line) => line.size))
            : blocks
                  .filter((block) => block.role === undefined || block.role === 'body')
                  .flatMap((block) => block.lines.map((line) => line.size));
    const positive = pool.filter((size) => size > 0);
    return positive.length > 0 ? median(positive) : null;
}

function inferHeadingLevel(block: IBlock, bodySize: number | null): TOcrHeadingLevel {
    if (block.headingLevel !== undefined) {
        return block.headingLevel;
    }
    if (bodySize !== null && bodySize > 0) {
        const ratio = blockMedianSize(block) / bodySize;
        if (ratio >= HEADING_LEVEL1_SIZE_RATIO) {
            return 1;
        }
        if (ratio >= HEADING_MIN_SIZE_RATIO) {
            return 2;
        }
    }
    return 2;
}

function looksLikeUntaggedHeading(block: IBlock, bodySize: number | null): boolean {
    if (block.role !== undefined || bodySize === null || bodySize <= 0) {
        return false;
    }
    if (block.lines.length === 0 || block.lines.length > HEADING_MAX_LINES) {
        return false;
    }
    if (blockMedianSize(block) < bodySize * HEADING_MIN_SIZE_RATIO) {
        return false;
    }
    const text = block.lines
        .map((line) => line.text.trim())
        .filter(Boolean)
        .join(' ');
    if (lettersOf(text) < 2) {
        return false;
    }
    return !/[,;-]\s*$/u.test(text);
}

/**
 * A column's paragraphs: an explicit `paragraphBreak` (from hOCR `ocr_par`)
 * starts one unless it bisects a word. A block starts one unless it continues a sentence
 * (a hyphenated word, a small letter), and so does a line indented past its
 * neighbours and the line before, or one after a line that stops short. A
 * right-to-left column is indented from the right and stops short on the
 * left. A line-end hyphen joins the word it splits.
 */
function paragraphsOf(blocks: readonly IBlock[], direction: TDocumentTextDirection) {
    const lines = blocks
        .flatMap((block) =>
            block.lines.map((line, index) => ({
                line,
                startsBlock: index === 0,
            })),
        )
        .filter(({ line }) => line.text.trim() !== '');
    // Edges as distances into the column from the side its lines start on.
    const start = (line: ILine) => (direction === 'rtl' ? -line.high : line.low);
    const end = (line: ILine) => (direction === 'rtl' ? -line.low : line.high);
    const near = (index: number, edge: (line: ILine) => number) =>
        median(lines.slice(Math.max(0, index - NEIGHBOURHOOD), index + NEIGHBOURHOOD + 1).map(({ line }) => edge(line)));
    const paragraphs: string[] = [];
    lines.forEach(({ line, startsBlock }, index) => {
        const text = line.text.trim();
        const previous = paragraphs.at(-1);
        // Beside a drop cap the second line is as indented as the first.
        const indented =
            start(line) > near(index, start) + INDENT_SHARE * line.size &&
            (index === 0 || start(line) > start(lines[index - 1]!.line) + INDENT_SHARE * line.size);
        const afterShort = index > 0 && end(lines[index - 1]!.line) < near(index - 1, end) - SHORT_LINE_SHARE * line.size;
        const hyphenated = previous !== undefined && /\p{L}-$/u.test(previous);
        const lowerCase = /^\p{Ll}/u.test(text);
        if (hyphenated && lowerCase && !indented && !afterShort) {
            paragraphs[paragraphs.length - 1] = previous.slice(0, -1) + text;
        } else if (
            previous === undefined ||
            line.paragraphBreak === true ||
            indented ||
            afterShort ||
            (startsBlock && !hyphenated && !lowerCase)
        ) {
            paragraphs.push(text);
        } else {
            paragraphs[paragraphs.length - 1] = `${previous} ${text}`;
        }
    });
    return paragraphs;
}

/** A region of columns given left to right, listed in the order the region reads them. */
function regionOf(
    columns: readonly (readonly IBlock[])[],
    metadata?: { kind?: TDocumentTextRegionKind; headingLevel?: TOcrHeadingLevel },
): IDocumentTextRegion {
    const direction = directionOf(columns.flat());
    const ordered = direction === 'rtl' ? [...columns].reverse() : columns;
    return {
        columns: ordered.map((blocks) => paragraphsOf(blocks, directionOf(blocks))),
        direction,
        ...(metadata?.kind === undefined ? {} : { kind: metadata.kind }),
        ...(metadata?.headingLevel === undefined ? {} : { headingLevel: metadata.headingLevel }),
    };
}

function headingRegionOf(block: IBlock, bodySize: number | null): IDocumentTextRegion {
    const direction = directionOf([block]);
    const joined = block.lines
        .map((line) => line.text.trim())
        .filter(Boolean)
        .reduce((acc, text) => {
            if (!acc) {
                return text;
            }
            if (/\p{L}-$/u.test(acc) && /^\p{Ll}/u.test(text)) {
                return acc.slice(0, -1) + text;
            }
            return `${acc} ${text}`;
        }, '');
    return {
        columns: [joined ? [joined] : []],
        direction,
        kind: 'heading',
        headingLevel: inferHeadingLevel(block, bodySize),
    };
}

function tableRegionOf(tableBlocks: readonly IBlock[]): IDocumentTextRegion {
    const direction = directionOf(tableBlocks);
    let rows = 0;
    let cols = 0;
    const grouped = new Map<string, { cell: IOcrTableCellLocation; blocks: IBlock[] }>();
    for (const block of tableBlocks) {
        const cell = block.tableCell;
        if (!cell) {
            continue;
        }
        const rowSpan = cell.rowSpan ?? 1;
        const colSpan = cell.colSpan ?? 1;
        rows = Math.max(rows, cell.row + rowSpan);
        cols = Math.max(cols, cell.col + colSpan);
        const key = `${cell.row}:${cell.col}`;
        const existing = grouped.get(key);
        if (existing) {
            existing.blocks.push(block);
        } else {
            grouped.set(key, { cell, blocks: [block] });
        }
    }
    if (rows === 0 || cols === 0 || rows > OCR_MAX_TABLE_ROWS || cols > OCR_MAX_TABLE_COLS) {
        return regionOf([tableBlocks]);
    }
    const cells: IDocumentTextTableCell[] = [];
    const fallbackRows: string[][] = Array.from({ length: rows }, () => []);
    const sortedEntries = [...grouped.values()].sort((a, b) => a.cell.row - b.cell.row || a.cell.col - b.cell.col);
    for (const { cell, blocks } of sortedEntries) {
        const cellDirection = directionOf(blocks);
        const paragraphs = paragraphsOf(blocks, cellDirection);
        cells.push({
            row: cell.row,
            col: cell.col,
            ...(cell.rowSpan === undefined ? {} : { rowSpan: cell.rowSpan }),
            ...(cell.colSpan === undefined ? {} : { colSpan: cell.colSpan }),
            paragraphs,
            direction: cellDirection,
        });
        const summary = paragraphs.join(' ').trim();
        if (summary) {
            fallbackRows[cell.row]!.push(summary);
        }
    }
    const fallbackLines = fallbackRows.map((rowCells) => rowCells.join('\t')).filter(Boolean);
    return {
        columns: [fallbackLines.length > 0 ? fallbackLines : ['']],
        direction,
        kind: 'table',
        table: { rows, cols, cells },
    };
}

function isPlainProseRegion(region: IDocumentTextRegion) {
    return region.kind === undefined || region.kind === 'prose';
}

/**
 * How an EVB OCR layer sets its page: blocks that carry explicit semantic roles
 * (`heading`, `table`, `note`, `caption`, `header`, `footer`, `aside`) keep
 * their structure; remaining blocks that span the gutter run across the page,
 * and blocks on either side of it, read in the same stretch, form columns, in
 * reading order: right to left where most of their letters read that way.
 */
export function readOcrLayerLayout(lines: readonly IPdfOcrLayerLine[]): IDocumentTextPageLayout {
    const blocks = blocksOf(lines);
    if (blocks.length === 0) {
        return { regions: [] };
    }
    const bodySize = estimateBodyFontSize(blocks);
    const pageWidth = Math.max(...blocks.map((block) => block.high)) - Math.min(...blocks.map((block) => block.low));
    const isNarrow = (block: IBlock) => block.high - block.low < ASIDE_MAX_WIDTH_SHARE * pageWidth;
    // A one-word line has no measured width, so a centered heading is narrow
    // too; only narrow untagged text beside the band the wider blocks span is an aside.
    const wide = blocks.filter((block) => !isNarrow(block));
    const bandLow = wide.length > 0 ? Math.min(...wide.map((block) => block.low)) : -Infinity;
    const bandHigh = wide.length > 0 ? Math.max(...wide.map((block) => block.high)) : Infinity;
    const isImplicitAside = (block: IBlock) =>
        block.role === undefined && isNarrow(block) && (block.low < bandLow || block.high > bandHigh);

    const flowBlocks = blocks.filter((block) => !isImplicitAside(block));
    const asideBlocks = blocks.filter(isImplicitAside);
    const regions: IDocumentTextRegion[] = [];

    if (flowBlocks.length > 0) {
        // The text's extent, from multi-line prose blocks: specks, page edges,
        // headers, or tables must not distort the column gutter.
        const proseLike = flowBlocks.filter((block) => block.role === undefined || block.role === 'body');
        const columns = proseLike.filter((block) => block.lines.length >= EXTENT_MIN_LINES);
        const extent = columns.length > 0 ? columns : proseLike.length > 0 ? proseLike : flowBlocks;
        const left = Math.min(...extent.map((block) => block.low));
        const right = Math.max(...extent.map((block) => block.high));
        const gutter = (left + right) / 2;
        const slack = GUTTER_SLACK_SHARE * (right - left);
        const sideOf = (block: IBlock): TSide | null =>
            block.high <= gutter + slack ? 'left' : block.low >= gutter - slack ? 'right' : null;
        const hasTwoColumns = flowBlocks.some((block) => sideOf(block) === 'left') && flowBlocks.some((block) => sideOf(block) === 'right');
        let open: Map<TSide, IBlock[]> | null = null;
        const close = () => {
            const current = open;
            if (!current) {
                return;
            }
            const sides = SIDES.map((side) => current.get(side)).filter((side) => side !== undefined);
            const overlap =
                sides.length === 2 &&
                Math.min(...sides.map((side) => Math.max(...side.map((block) => block.top)))) >
                    Math.max(...sides.map((side) => Math.min(...side.map((block) => block.bottom))));
            regions.push(overlap ? regionOf(sides) : regionOf([sides.flat().sort((a, b) => b.top - a.top)]));
            open = null;
        };

        for (let index = 0; index < flowBlocks.length; index += 1) {
            const block = flowBlocks[index]!;
            if (block.role === 'table' && block.tableCell !== undefined) {
                close();
                const tableId = block.tableCell.tableId;
                const tableBlocks: IBlock[] = [block];
                while (
                    index + 1 < flowBlocks.length &&
                    flowBlocks[index + 1]!.role === 'table' &&
                    flowBlocks[index + 1]!.tableCell?.tableId === tableId
                ) {
                    index += 1;
                    tableBlocks.push(flowBlocks[index]!);
                }
                regions.push(tableRegionOf(tableBlocks));
                continue;
            }
            if (block.role === 'heading') {
                close();
                regions.push(headingRegionOf(block, bodySize));
                continue;
            }
            if (
                block.role === 'note' ||
                block.role === 'caption' ||
                block.role === 'header' ||
                block.role === 'footer' ||
                block.role === 'aside'
            ) {
                close();
                regions.push(regionOf([[block]], { kind: block.role }));
                continue;
            }
            const side = sideOf(block);
            if (side === null && block.role === undefined && looksLikeUntaggedHeading(block, bodySize)) {
                close();
                regions.push(headingRegionOf(block, bodySize));
                continue;
            }
            if (
                hasTwoColumns &&
                open !== null &&
                side === null &&
                block.role === undefined &&
                letterCount(block) < FULL_WIDTH_MIN_LETTERS
            ) {
                asideBlocks.push(block);
                continue;
            }
            if (side === null) {
                close();
                regions.push(regionOf([[block]]));
                continue;
            }
            open ??= new Map();
            open.set(side, [...(open.get(side) ?? []), block]);
        }
        close();
    }
    if (asideBlocks.length > 0) {
        regions.push(regionOf([asideBlocks]));
    }
    // Consecutive single-column prose runs (or note runs) that read the same way merge cleanly.
    const merged: IDocumentTextRegion[] = [];
    for (const region of regions.filter((entry) => entry.kind === 'table' || entry.columns.some((column) => column.length > 0))) {
        const previous = merged.at(-1);
        const canMergeProse =
            previous !== undefined &&
            isPlainProseRegion(previous) &&
            isPlainProseRegion(region) &&
            previous.columns.length === 1 &&
            region.columns.length === 1 &&
            previous.direction === region.direction;
        const canMergeNotes =
            previous !== undefined &&
            previous.kind === 'note' &&
            region.kind === 'note' &&
            previous.columns.length === 1 &&
            region.columns.length === 1 &&
            previous.direction === region.direction;
        if (canMergeProse || canMergeNotes) {
            merged[merged.length - 1] = {
                ...previous,
                columns: [[...previous.columns[0]!, ...region.columns[0]!]],
                direction: region.direction,
            };
        } else {
            merged.push(region);
        }
    }
    return { regions: merged };
}
