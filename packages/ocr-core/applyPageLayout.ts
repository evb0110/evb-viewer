import {
    decodeOcrLayoutRoleGrid,
    OCR_PAGE_LAYOUT_CHANNEL,
    type IOcrColumnGutter,
    type IOcrPageLayoutAnalysis,
} from '@contracts/ocrPageLayout';
import type {
    IOcrStructuredLine,
    IOcrStructuredPageLayer,
    IOcrStructuredWord,
    TOcrBlockRole,
    TOcrHeadingLevel,
} from '@contracts/ocrStructuredPageLayer';
import { strongTextDirection } from '@ocr-core/readOcrLayerLayout';
import type { IHocrPage, IHocrTextWord, THocrBox } from '@ocr-core/hocrReading';

/**
 * Option B layout-guided post-OCR structuring:
 * 1. Keeps full-page Tesseract `PSM 3` recognition as the source of truth
 *    (preserving `multilingualFusion` and `earlyPrintReading`).
 * 2. Drops low-confidence figure gibberish words inside confident `figure`
 *    masks without deleting captions, labels, or high-confidence text.
 * 3. Detects whether Tesseract lines demonstrably bridge a confident column
 *    gutter so `recognizeOcrPages` can selectively re-OCR padded column crops.
 * 4. Tags each output block with its semantic role (`body`, `heading`, `table`,
 *    `note`, `caption`, `header`, `footer`, `aside`) and solves reading order
 *    deterministically across spanning headings, LTR/RTL columns, and bottom notes.
 */

const FIGURE_GIBBERISH_MASK_MIN = 0.65;
const FIGURE_GIBBERISH_WORD_MAX_CONF = 62;
const FIGURE_LEGIBLE_LINE_MIN_LETTERS = 3;
const FIGURE_LEGIBLE_LINE_MIN_CONF = 74;

const BRIDGE_GUTTER_MIN_CONF = 0.62;
const BRIDGE_SIDE_MIN_SHARE = 0.14;
const BRIDGE_MIN_LINES = 2;

export interface IRoleScores {
    body: number;
    heading: number;
    table: number;
    figure: number;
    note: number;
    headerFooter: number;
    caption: number;
    aside: number;
    colGutter: number;
}

/** Samples the mean probability of each of the 9 `PageLayoutNet` channels inside a normalized box. */
export function sampleLayoutRoleScores(
    grid: Uint8Array,
    gridW: number,
    gridH: number,
    box: THocrBox,
    rasterW: number,
    rasterH: number,
): IRoleScores {
    const plane = gridW * gridH;
    const nx1 = Math.max(0, Math.min(1, box[0] / Math.max(1, rasterW)));
    const ny1 = Math.max(0, Math.min(1, box[1] / Math.max(1, rasterH)));
    const nx2 = Math.max(0, Math.min(1, box[2] / Math.max(1, rasterW)));
    const ny2 = Math.max(0, Math.min(1, box[3] / Math.max(1, rasterH)));
    const x1 = Math.max(0, Math.min(gridW - 1, Math.floor(nx1 * gridW)));
    const y1 = Math.max(0, Math.min(gridH - 1, Math.floor(ny1 * gridH)));
    const x2 = Math.max(x1 + 1, Math.min(gridW, Math.ceil(nx2 * gridW)));
    const y2 = Math.max(y1 + 1, Math.min(gridH, Math.ceil(ny2 * gridH)));
    const count = (x2 - x1) * (y2 - y1);
    const inv = count > 0 ? 1 / (count * 255) : 0;

    const avgChannel = (channel: number) => {
        const offset = channel * plane;
        let sum = 0;
        for (let y = y1; y < y2; y += 1) {
            const row = offset + y * gridW;
            for (let x = x1; x < x2; x += 1) {
                sum += grid[row + x]!;
            }
        }
        return sum * inv;
    };

    return {
        body: avgChannel(OCR_PAGE_LAYOUT_CHANNEL.body),
        heading: avgChannel(OCR_PAGE_LAYOUT_CHANNEL.heading),
        table: avgChannel(OCR_PAGE_LAYOUT_CHANNEL.table),
        figure: avgChannel(OCR_PAGE_LAYOUT_CHANNEL.figure),
        note: avgChannel(OCR_PAGE_LAYOUT_CHANNEL.note),
        headerFooter: avgChannel(OCR_PAGE_LAYOUT_CHANNEL.headerFooter),
        caption: avgChannel(OCR_PAGE_LAYOUT_CHANNEL.caption),
        aside: avgChannel(OCR_PAGE_LAYOUT_CHANNEL.aside),
        colGutter: avgChannel(OCR_PAGE_LAYOUT_CHANNEL.colGutter),
    };
}

function letterCount(text: string) {
    return text.match(/\p{L}/gu)?.length ?? 0;
}

function median(values: number[]) {
    if (values.length === 0) {
        return 0;
    }
    const sorted = [...values].sort((a, b) => a - b);
    return sorted[Math.floor(sorted.length / 2)]!;
}

/**
 * Checks whether full-page `PSM 3` merged two columns across a confident
 * `PageLayoutNet` column gutter. Returns the primary bridged gutter (in
 * normalized page coordinates) if `>= BRIDGE_MIN_LINES` body lines cross it.
 */
export function findBridgedColumnGutter(
    pages: readonly IHocrPage[],
    analysis: IOcrPageLayoutAnalysis,
    rasterW: number,
    rasterH: number,
): IOcrColumnGutter | null {
    const grid = decodeOcrLayoutRoleGrid(analysis);
    if (!grid || analysis.columnGutters.length === 0) {
        return null;
    }
    const lines = pages.flatMap((page) => page.blocks.flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines)));
    if (lines.length < BRIDGE_MIN_LINES) {
        return null;
    }
    let bestGutter: IOcrColumnGutter | null = null;
    let bestBridged = 0;

    for (const gutter of analysis.columnGutters) {
        if (gutter.confidence < BRIDGE_GUTTER_MIN_CONF) {
            continue;
        }
        const gx = gutter.x * rasterW;
        const gy1 = gutter.yTop * rasterH;
        const gy2 = gutter.yBottom * rasterH;
        let bridged = 0;
        for (const line of lines) {
            const [lx1, ly1, lx2, ly2] = line.box;
            const cy = 0.5 * (ly1 + ly2);
            if (cy < gy1 || cy > gy2) {
                continue;
            }
            const width = lx2 - lx1;
            if (width <= 0) {
                continue;
            }
            const leftShare = (gx - lx1) / width;
            const rightShare = (lx2 - gx) / width;
            if (leftShare < BRIDGE_SIDE_MIN_SHARE || rightShare < BRIDGE_SIDE_MIN_SHARE) {
                continue;
            }
            const scores = sampleLayoutRoleScores(grid, analysis.gridWidth, analysis.gridHeight, line.box, rasterW, rasterH);
            // Do not split intentional full-width headings, tables, or headers/footers.
            if (scores.heading >= 0.45 || scores.table >= 0.45 || scores.headerFooter >= 0.5) {
                continue;
            }
            bridged += 1;
        }
        if (bridged >= BRIDGE_MIN_LINES && bridged > bestBridged) {
            bestBridged = bridged;
            bestGutter = gutter;
        }
    }
    return bestGutter;
}

/**
 * Drops low-confidence figure gibberish words from hOCR pages post-OCR, leaving
 * captions, diagram labels, and confident text intact.
 */
export function filterFigureNoiseHocrPages(
    pages: readonly IHocrPage[],
    analysis: IOcrPageLayoutAnalysis,
    rasterW: number,
    rasterH: number,
): IHocrPage[] {
    const grid = decodeOcrLayoutRoleGrid(analysis);
    if (!grid || analysis.figureBoxes.length === 0) {
        return [...pages];
    }
    return pages.map((page) => ({
        ...page,
        blocks: page.blocks
            .map((block) => ({
                ...block,
                paragraphs: block.paragraphs
                    .map((paragraph) => ({
                        ...paragraph,
                        lines: paragraph.lines
                            .map((line) => {
                                const lineScores = sampleLayoutRoleScores(
                                    grid,
                                    analysis.gridWidth,
                                    analysis.gridHeight,
                                    line.box,
                                    rasterW,
                                    rasterH,
                                );
                                // Never filter captions or lines with strong non-figure text signal.
                                if (
                                    lineScores.figure < FIGURE_GIBBERISH_MASK_MIN ||
                                    lineScores.caption >= 0.35 ||
                                    lineScores.heading >= 0.4 ||
                                    lineScores.table >= 0.4 ||
                                    lineScores.body >= 0.5
                                ) {
                                    return line;
                                }
                                // Keep lines that clearly hold legible diagram/map labels.
                                const totalLetters = line.words.reduce((sum, w) => sum + letterCount(w.text), 0);
                                const meanConf =
                                    line.words.length > 0 ? line.words.reduce((sum, w) => sum + w.confidence, 0) / line.words.length : 0;
                                if (totalLetters >= FIGURE_LEGIBLE_LINE_MIN_LETTERS && meanConf >= FIGURE_LEGIBLE_LINE_MIN_CONF) {
                                    return line;
                                }
                                const keptWords = line.words.filter((word: IHocrTextWord) => {
                                    const wordScores = sampleLayoutRoleScores(
                                        grid,
                                        analysis.gridWidth,
                                        analysis.gridHeight,
                                        word.box,
                                        rasterW,
                                        rasterH,
                                    );
                                    if (wordScores.figure < FIGURE_GIBBERISH_MASK_MIN) {
                                        return true;
                                    }
                                    // Preserve high-confidence legible words even inside figures (e.g. map labels).
                                    if (word.confidence >= FIGURE_GIBBERISH_WORD_MAX_CONF && letterCount(word.text) >= 2) {
                                        return true;
                                    }
                                    return false;
                                });
                                return { ...line, words: keptWords };
                            })
                            .filter((line) => line.words.length > 0),
                    }))
                    .filter((paragraph) => paragraph.lines.length > 0),
            }))
            .filter((block) => block.paragraphs.length > 0),
    }));
}

/**
 * Same figure-noise filter as `filterFigureNoiseHocrPages`, while remapping
 * early-print `edits` word ordinals so kept words retain exact edit alignment.
 */
export function filterFigureNoiseHocrPagesWithEdits(
    pages: readonly IHocrPage[],
    edits: ReadonlyMap<number, string>,
    analysis: IOcrPageLayoutAnalysis,
    rasterW: number,
    rasterH: number,
): { pages: IHocrPage[]; edits: ReadonlyMap<number, string> } {
    if (edits.size === 0) {
        return {
            pages: filterFigureNoiseHocrPages(pages, analysis, rasterW, rasterH),
            edits,
        };
    }
    const grid = decodeOcrLayoutRoleGrid(analysis);
    if (!grid || analysis.figureBoxes.length === 0) {
        return { pages: [...pages], edits };
    }
    let oldOrdinal = 0;
    let newOrdinal = 0;
    const remappedEdits = new Map<number, string>();
    const filteredPages = pages.map((page) => ({
        ...page,
        blocks: page.blocks
            .map((block) => ({
                ...block,
                paragraphs: block.paragraphs
                    .map((paragraph) => ({
                        ...paragraph,
                        lines: paragraph.lines
                            .map((line) => {
                                const lineScores = sampleLayoutRoleScores(
                                    grid,
                                    analysis.gridWidth,
                                    analysis.gridHeight,
                                    line.box,
                                    rasterW,
                                    rasterH,
                                );
                                const skipLine =
                                    lineScores.figure < FIGURE_GIBBERISH_MASK_MIN ||
                                    lineScores.caption >= 0.35 ||
                                    lineScores.heading >= 0.4 ||
                                    lineScores.table >= 0.4 ||
                                    lineScores.body >= 0.5;
                                const totalLetters = line.words.reduce((sum, w) => sum + letterCount(w.text), 0);
                                const meanConf =
                                    line.words.length > 0 ? line.words.reduce((sum, w) => sum + w.confidence, 0) / line.words.length : 0;
                                const legibleLine =
                                    totalLetters >= FIGURE_LEGIBLE_LINE_MIN_LETTERS && meanConf >= FIGURE_LEGIBLE_LINE_MIN_CONF;
                                const keptWords: IHocrTextWord[] = [];
                                for (const word of line.words) {
                                    const ordinal = oldOrdinal;
                                    oldOrdinal += 1;
                                    let keep = true;
                                    if (!skipLine && !legibleLine) {
                                        const wordScores = sampleLayoutRoleScores(
                                            grid,
                                            analysis.gridWidth,
                                            analysis.gridHeight,
                                            word.box,
                                            rasterW,
                                            rasterH,
                                        );
                                        keep =
                                            wordScores.figure < FIGURE_GIBBERISH_MASK_MIN ||
                                            (word.confidence >= FIGURE_GIBBERISH_WORD_MAX_CONF && letterCount(word.text) >= 2);
                                    }
                                    if (keep) {
                                        const edited = edits.get(ordinal);
                                        if (edited !== undefined) {
                                            remappedEdits.set(newOrdinal, edited);
                                        }
                                        newOrdinal += 1;
                                        keptWords.push(word);
                                    }
                                }
                                return { ...line, words: keptWords };
                            })
                            .filter((line) => line.words.length > 0),
                    }))
                    .filter((paragraph) => paragraph.lines.length > 0),
            }))
            .filter((block) => block.paragraphs.length > 0),
    }));
    return { pages: filteredPages, edits: remappedEdits };
}

function translateBox(box: THocrBox, dx: number, dy: number): THocrBox {
    return [box[0] + dx, box[1] + dy, box[2] + dx, box[3] + dy];
}

/** Translates all hOCR coordinates from a cropped image back into full-page raster pixels. */
export function offsetHocrPages(pages: readonly IHocrPage[], dx: number, dy: number): IHocrPage[] {
    if (dx === 0 && dy === 0) {
        return [...pages];
    }
    return pages.map((page) => ({
        ...page,
        blocks: page.blocks.map((block) => ({
            ...block,
            box: translateBox(block.box, dx, dy),
            paragraphs: block.paragraphs.map((paragraph) => ({
                ...paragraph,
                box: translateBox(paragraph.box, dx, dy),
                lines: paragraph.lines.map((line) => ({
                    ...line,
                    box: translateBox(line.box, dx, dy),
                    words: line.words.map((word) => ({
                        ...word,
                        box: translateBox(word.box, dx, dy),
                    })),
                })),
            })),
        })),
    }));
}

/**
 * Replaces full-page lines inside a bridged column gutter band `[yTop, yBottom]`
 * with cleanly separated left/right column crop recognitions, preserving any
 * lines outside the band (running headers, titles, bottom notes).
 *
 * Safety invariant: if the column re-OCR recovers fewer than 75% of the replaced
 * lines' letters, keeps the original full-page lines unchanged.
 */
export function replaceBridgedGutterLines(
    fullPages: readonly IHocrPage[],
    leftCropPages: readonly IHocrPage[],
    rightCropPages: readonly IHocrPage[],
    gutter: IOcrColumnGutter,
    rasterW: number,
    rasterH: number,
): IHocrPage[] {
    const gx = gutter.x * rasterW;
    const gy1 = gutter.yTop * rasterH;
    const gy2 = gutter.yBottom * rasterH;

    let replacedLetters = 0;
    const retainedBlocks = fullPages.flatMap((page) =>
        page.blocks
            .map((block) => ({
                ...block,
                paragraphs: block.paragraphs
                    .map((paragraph) => ({
                        ...paragraph,
                        lines: paragraph.lines.filter((line) => {
                            const cy = 0.5 * (line.box[1] + line.box[3]);
                            if (cy >= gy1 && cy <= gy2) {
                                replacedLetters += line.words.reduce((sum, w) => sum + letterCount(w.text), 0);
                                return false;
                            }
                            return true;
                        }),
                    }))
                    .filter((paragraph) => paragraph.lines.length > 0),
            }))
            .filter((block) => block.paragraphs.length > 0),
    );

    // Filter out duplicate boundary words that fall well onto the opposite side of the gutter.
    const filterColumnSide = (pages: readonly IHocrPage[], side: 'left' | 'right') =>
        pages.flatMap((page) =>
            page.blocks
                .map((block) => ({
                    ...block,
                    paragraphs: block.paragraphs
                        .map((paragraph) => ({
                            ...paragraph,
                            lines: paragraph.lines
                                .map((line) => ({
                                    ...line,
                                    words: line.words.filter((word) => {
                                        const cx = 0.5 * (word.box[0] + word.box[2]);
                                        return side === 'left' ? cx <= gx : cx > gx;
                                    }),
                                }))
                                .filter((line) => line.words.length > 0),
                        }))
                        .filter((paragraph) => paragraph.lines.length > 0),
                }))
                .filter((block) => block.paragraphs.length > 0),
        );

    const leftBlocks = filterColumnSide(leftCropPages, 'left');
    const rightBlocks = filterColumnSide(rightCropPages, 'right');
    const recoveredLetters = [...leftBlocks, ...rightBlocks].reduce(
        (sum, block) =>
            sum +
            block.paragraphs.reduce(
                (pSum, p) => pSum + p.lines.reduce((lSum, l) => lSum + l.words.reduce((wSum, w) => wSum + letterCount(w.text), 0), 0),
                0,
            ),
        0,
    );
    if (replacedLetters > 0 && recoveredLetters < replacedLetters * 0.75) {
        return [...fullPages];
    }
    const basePage = fullPages[0];
    return [
        {
            box: basePage?.box ?? [0, 0, rasterW, rasterH],
            width: basePage?.width ?? rasterW,
            height: basePage?.height ?? rasterH,
            blocks: [...retainedBlocks, ...leftBlocks, ...rightBlocks],
        },
    ];
}

interface IScoredBlock {
    readonly block: IOcrStructuredPageLayer['blocks'][number];
    readonly bbox: [number, number, number, number];
    readonly role: TOcrBlockRole;
    readonly headingLevel?: TOcrHeadingLevel;
    readonly scores: IRoleScores;
    readonly direction: 'ltr' | 'rtl';
    readonly originalIndex: number;
}

function blockBbox(lines: readonly IOcrStructuredLine[]): [number, number, number, number] {
    let x1 = Infinity;
    let y1 = Infinity;
    let x2 = -Infinity;
    let y2 = -Infinity;
    for (const line of lines) {
        x1 = Math.min(x1, line.bbox[0]);
        y1 = Math.min(y1, line.bbox[1]);
        x2 = Math.max(x2, line.bbox[2]);
        y2 = Math.max(y2, line.bbox[3]);
    }
    return [x1, y1, x2, y2];
}

function blockText(lines: readonly IOcrStructuredLine[]) {
    return lines.map((line) => line.words.map((word) => word.text).join(' ')).join(' ');
}

function blockMedianLineHeight(lines: readonly IOcrStructuredLine[]) {
    return median(lines.map((line) => Math.max(1, line.bbox[3] - line.bbox[1])));
}

function classifyBlockRole(
    block: IOcrStructuredPageLayer['blocks'][number],
    bbox: [number, number, number, number],
    scores: IRoleScores,
    bodyHeight: number,
    rasterH: number,
): { role: TOcrBlockRole; headingLevel?: TOcrHeadingLevel } {
    // Respect explicit tableCell metadata if already assigned by TableGridNet.
    if (block.role === 'table' && block.tableCell !== undefined) {
        return { role: 'table' };
    }
    const centerY = (0.5 * (bbox[1] + bbox[3])) / Math.max(1, rasterH);
    const medH = blockMedianLineHeight(block.lines);
    const sizeRatio = bodyHeight > 0 ? medH / bodyHeight : 1.0;

    if (scores.table >= 0.45 && scores.table >= scores.body * 0.85) {
        return { role: 'table' };
    }
    if (scores.headerFooter >= 0.45 && (centerY <= 0.14 || centerY >= 0.86) && block.lines.length <= 2) {
        return { role: centerY <= 0.5 ? 'header' : 'footer' };
    }
    if (scores.caption >= 0.42 && scores.caption >= scores.body * 0.75 && block.lines.length <= 4) {
        return { role: 'caption' };
    }
    if (scores.note >= 0.42 && centerY >= 0.45 && scores.note >= scores.body * 0.75) {
        return { role: 'note' };
    }
    if (
        (scores.heading >= 0.42 && block.lines.length <= 3) ||
        (scores.heading >= 0.25 && sizeRatio >= 1.25 && block.lines.length <= 2) ||
        (block.role === 'heading' && block.lines.length <= 3)
    ) {
        const headingLevel: TOcrHeadingLevel = sizeRatio >= 1.55 ? 1 : sizeRatio >= 1.22 ? 2 : 3;
        return { role: 'heading', headingLevel };
    }
    if (scores.aside >= 0.45 && scores.aside >= scores.body * 0.8) {
        return { role: 'aside' };
    }
    if (block.role !== undefined) {
        return {
            role: block.role,
            ...(block.headingLevel === undefined ? {} : { headingLevel: block.headingLevel }),
        };
    }
    return { role: 'body' };
}

/**
 * Applies `PageLayoutNet` semantic role tagging and deterministic reading-order
 * sorting onto a built `IOcrStructuredPageLayer`.
 *
 * Guarantees:
 * - Zero words are dropped or altered (figure noise filtering happens on hOCR before edits).
 * - Multi-column body blocks are ordered cleanly by column (respecting LTR/RTL)
 *   between spanning headings/tables, with running headers first and notes/footers last.
 */
export function applyPageLayoutToStructuredLayer(
    layer: IOcrStructuredPageLayer,
    analysis: IOcrPageLayoutAnalysis,
): IOcrStructuredPageLayer {
    const grid = decodeOcrLayoutRoleGrid(analysis);
    if (!grid || layer.blocks.length === 0) {
        return layer;
    }
    const { rasterWidthPx: rasterW, rasterHeightPx: rasterH } = layer;

    // Estimate page body median line height from multi-line blocks.
    const multiLineHeights = layer.blocks
        .filter((block) => block.lines.length >= 2)
        .flatMap((block) => block.lines.map((line) => Math.max(1, line.bbox[3] - line.bbox[1])));
    const allHeights = layer.blocks.flatMap((block) => block.lines.map((line) => Math.max(1, line.bbox[3] - line.bbox[1])));
    const bodyHeight = median(multiLineHeights.length > 0 ? multiLineHeights : allHeights);

    // Tesseract sometimes attaches the end of a running title and the
    // outer folio to a column. Score a separated first line on its own.
    const blocks = layer.blocks.flatMap((block) => {
        const [first, next] = block.lines;
        if (!first || !next || block.role !== undefined || first.bbox[3] > 0.14 * rasterH || next.bbox[1] - first.bbox[3] < bodyHeight) {
            return [block];
        }
        const scores = sampleLayoutRoleScores(grid, analysis.gridWidth, analysis.gridHeight, first.bbox, rasterW, rasterH);
        if (scores.headerFooter < 0.45 || scores.headerFooter <= scores.heading || scores.headerFooter <= scores.table) {
            return [block];
        }
        return [{ lines: [first] }, { lines: block.lines.slice(1) }];
    });
    const scored: IScoredBlock[] = blocks.map((block, originalIndex) => {
        const bbox = blockBbox(block.lines);
        const scores = sampleLayoutRoleScores(grid, analysis.gridWidth, analysis.gridHeight, bbox, rasterW, rasterH);
        const classified = classifyBlockRole(block, bbox, scores, bodyHeight, rasterH);
        const dir = strongTextDirection(blockText(block.lines)) ?? block.lines[0]?.direction ?? 'ltr';
        return {
            block: {
                ...block,
                role: classified.role,
                ...(classified.headingLevel === undefined ? {} : { headingLevel: classified.headingLevel }),
            },
            bbox,
            role: classified.role,
            ...(classified.headingLevel === undefined ? {} : { headingLevel: classified.headingLevel }),
            scores,
            direction: dir,
            originalIndex,
        };
    });

    // Partition headers (top), main content flow, notes (bottom), and footers (bottommost).
    const headers = scored.filter((item) => item.role === 'header').sort((a, b) => a.bbox[1] - b.bbox[1]);
    // Order pieces of each header row along its text direction. Its
    // folios can be taller than the title and start a few pixels higher.
    for (let start = 0; start < headers.length;) {
        const row = headers[start]!;
        let end = start + 1;
        while (end < headers.length && headers[end]!.bbox[1] < row.bbox[3]) {
            end++;
        }
        const parts = headers.slice(start, end);
        const rtl = strongTextDirection(parts.map((part) => blockText(part.block.lines)).join(' ')) === 'rtl';
        parts.sort((a, b) => (rtl ? b.bbox[0] - a.bbox[0] : a.bbox[0] - b.bbox[0]));
        headers.splice(start, parts.length, ...parts);
        start = end;
    }
    const notes = scored.filter((item) => item.role === 'note').sort((a, b) => a.bbox[1] - b.bbox[1]);
    const footers = scored.filter((item) => item.role === 'footer').sort((a, b) => a.bbox[1] - b.bbox[1]);
    const main = scored.filter((item) => item.role !== 'header' && item.role !== 'note' && item.role !== 'footer');

    // Determine dominant reading direction of main flow for multi-column ordering.
    const rtlLetters = main.reduce((sum, item) => sum + (item.direction === 'rtl' ? letterCount(blockText(item.block.lines)) : 0), 0);
    const ltrLetters = main.reduce((sum, item) => sum + (item.direction === 'ltr' ? letterCount(blockText(item.block.lines)) : 0), 0);
    const pageRtl = rtlLetters > ltrLetters;

    // Order main blocks using the strongest confident column gutter if present.
    const primaryGutter = analysis.columnGutters
        .filter((gutter) => gutter.confidence >= 0.55)
        .sort((a, b) => b.confidence - a.confidence)[0];

    let orderedMain: IScoredBlock[];
    if (primaryGutter !== undefined) {
        const gx = primaryGutter.x * rasterW;
        const slack = 0.04 * rasterW;
        // Split into vertical bands separated by spanning items (headings/tables/wide blocks).
        const byTop = [...main].sort((a, b) => a.bbox[1] - b.bbox[1] || a.originalIndex - b.originalIndex);
        orderedMain = [];
        let leftCol: IScoredBlock[] = [];
        let rightCol: IScoredBlock[] = [];
        const flushColumns = () => {
            if (leftCol.length === 0 && rightCol.length === 0) {
                return;
            }
            leftCol.sort((a, b) => a.bbox[1] - b.bbox[1]);
            rightCol.sort((a, b) => a.bbox[1] - b.bbox[1]);
            if (pageRtl) {
                orderedMain.push(...rightCol, ...leftCol);
            } else {
                orderedMain.push(...leftCol, ...rightCol);
            }
            leftCol = [];
            rightCol = [];
        };
        for (const item of byTop) {
            const isLeft = item.bbox[2] <= gx + slack;
            const isRight = item.bbox[0] >= gx - slack;
            if (isLeft && !isRight) {
                leftCol.push(item);
            } else if (isRight && !isLeft) {
                rightCol.push(item);
            } else {
                flushColumns();
                orderedMain.push(item);
            }
        }
        flushColumns();
    } else {
        // Keep Tesseract's own vertical/column ordering when no strong gutter is detected,
        // except ensuring top-to-bottom consistency for separated roles.
        orderedMain = main;
    }

    const finalBlocks = [...headers, ...orderedMain, ...notes, ...footers].map((item) => item.block);

    // Ensure `spaceAfter` holds cleanly on every word except the page's last.
    const reindexedBlocks = finalBlocks.map((block, bIdx) => {
        const isLastBlock = bIdx === finalBlocks.length - 1;
        return {
            ...block,
            lines: block.lines.map((line, lIdx) => {
                const isLastLine = isLastBlock && lIdx === block.lines.length - 1;
                return {
                    ...line,
                    words: line.words.map((word: IOcrStructuredWord, wIdx) => ({
                        ...word,
                        spaceAfter: !(isLastLine && wIdx === line.words.length - 1),
                    })),
                };
            }),
        };
    });

    return {
        ...layer,
        blocks: reindexedBlocks,
    };
}
