import type {IDocumentTextPageLayout, IDocumentTextRegion, TDocumentTextDirection} from '@contracts/documentTextCatalog';
import type {IPdfOcrLayerLine} from '@contracts/pdfOcrTextVisibility';

// Letters of the scripts written right to left, and of the left-to-right
// scripts OCR reads beside them. Other letters, digits and marks are neutral.
export const RTL_STRONG_CHARACTER_RE = /(?=\p{L})[\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF]/u;
export const LTR_STRONG_CHARACTER_RE = /(?=\p{L})[A-Za-z\u00C0-\u02AF\u0370-\u052F\u1E00-\u1EFF\p{Script=Georgian}]/u;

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
}

interface IBlock {
    lines: ILine[];
    low: number;
    high: number;
    top: number;
    bottom: number;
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
    };
}

function blocksOf(lines: readonly IPdfOcrLayerLine[]) {
    const blocks: IBlock[] = [];
    for (const line of lines.map(lineOf)) {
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
    values.sort((a, b) => a - b);
    return values[Math.floor(values.length / 2)]!;
}

/**
 * A column's paragraphs: a block starts one unless it continues a sentence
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
        .filter(({line}) => line.text.trim() !== '');
    // Edges as distances into the column from the side its lines start on.
    const start = (line: ILine) => (direction === 'rtl' ? -line.high : line.low);
    const end = (line: ILine) => (direction === 'rtl' ? -line.low : line.high);
    const near = (index: number, edge: (line: ILine) => number) =>
        median(lines.slice(Math.max(0, index - NEIGHBOURHOOD), index + NEIGHBOURHOOD + 1).map(({line}) => edge(line)));
    const paragraphs: string[] = [];
    lines.forEach(({line, startsBlock}, index) => {
        const text = line.text.trim();
        const previous = paragraphs.at(-1);
        // Beside a drop cap the second line is as indented as the first.
        const indented =
            start(line) > near(index, start) + INDENT_SHARE * line.size &&
            (index === 0 || start(line) > start(lines[index - 1]!.line) + INDENT_SHARE * line.size);
        const afterShort = index > 0 && end(lines[index - 1]!.line) < near(index - 1, end) - SHORT_LINE_SHARE * line.size;
        const continues = previous !== undefined && (/\p{L}-$/u.test(previous) || /^\p{Ll}/u.test(text));
        if (previous === undefined || indented || afterShort || (startsBlock && !continues)) {
            paragraphs.push(text);
        } else if (/\p{L}-$/u.test(previous) && /^\p{Ll}/u.test(text)) {
            paragraphs[paragraphs.length - 1] = previous.slice(0, -1) + text;
        } else {
            paragraphs[paragraphs.length - 1] = `${previous} ${text}`;
        }
    });
    return paragraphs;
}

/** A region of columns given left to right, listed in the order the region reads them. */
function regionOf(columns: readonly (readonly IBlock[])[]): IDocumentTextRegion {
    const direction = directionOf(columns.flat());
    const ordered = direction === 'rtl' ? [...columns].reverse() : columns;
    return {
        columns: ordered.map((blocks) => paragraphsOf(blocks, directionOf(blocks))),
        direction,
    };
}

/**
 * How an EVB OCR layer sets its page: blocks that span the gutter run across
 * the page, and blocks on either side of it, read in the same stretch, form
 * columns, in reading order: right to left where most of their letters read
 * that way.
 */
export function readOcrLayerLayout(lines: readonly IPdfOcrLayerLine[]): IDocumentTextPageLayout {
    const blocks = blocksOf(lines);
    if (blocks.length === 0) {
        return {regions: []};
    }
    const pageWidth = Math.max(...blocks.map((block) => block.high)) - Math.min(...blocks.map((block) => block.low));
    const isNarrow = (block: IBlock) => block.high - block.low < ASIDE_MAX_WIDTH_SHARE * pageWidth;
    // A one-word line has no measured width, so a centered heading is narrow
    // too; only narrow text beside the band the wider blocks span is an aside.
    const wide = blocks.filter((block) => !isNarrow(block));
    const bandLow = Math.min(...wide.map((block) => block.low));
    const bandHigh = Math.max(...wide.map((block) => block.high));
    const isAside = (block: IBlock) => isNarrow(block) && (block.low < bandLow || block.high > bandHigh);
    const body = blocks.filter((block) => !isAside(block));
    const regions: IDocumentTextRegion[] = [];
    const aside = blocks.filter(isAside);
    if (body.length > 0) {
        // The text's extent, from blocks of several lines: specks and page
        // edges Tesseract read as one line would move the gutter.
        const columns = body.filter((block) => block.lines.length >= EXTENT_MIN_LINES);
        const extent = columns.length > 0 ? columns : body;
        const left = Math.min(...extent.map((block) => block.low));
        const right = Math.max(...extent.map((block) => block.high));
        const gutter = (left + right) / 2;
        const slack = GUTTER_SLACK_SHARE * (right - left);
        const sideOf = (block: IBlock): TSide | null =>
            block.high <= gutter + slack ? 'left' : block.low >= gutter - slack ? 'right' : null;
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
        for (const block of body) {
            const side = sideOf(block);
            if (side === null && letterCount(block) < FULL_WIDTH_MIN_LETTERS) {
                aside.push(block);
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
    if (aside.length > 0) {
        regions.push(regionOf([aside]));
    }
    // Consecutive single-column regions that read the same way read as one run.
    const merged: IDocumentTextRegion[] = [];
    for (const region of regions.filter((entry) => entry.columns.some((column) => column.length > 0))) {
        const previous = merged.at(-1);
        if (previous && previous.columns.length === 1 && region.columns.length === 1 && previous.direction === region.direction) {
            merged[merged.length - 1] = {
                columns: [[...previous.columns[0]!, ...region.columns[0]!]],
                direction: region.direction,
            };
        } else {
            merged.push(region);
        }
    }
    return {regions: merged};
}
