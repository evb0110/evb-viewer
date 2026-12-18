import type { IPdfTextContent, IPdfTextItem } from '@app/types/pdfDocument';
import { measureMetricsFontTextWidth, type ILoadedPdfMetricsFont } from '@app/modules/pdf-viewer/runtime/rendering/pdfMetricsFont';

interface IOcrRow {
    readonly baseline: number;
    readonly height: number;
    readonly words: IPdfTextItem[];
    left: number;
    right: number;
}

// The OCR writer positions words from cap top to baseline. The invisible
// font has essentially no descent. Reserve the lower quarter of the visual
// selection for descenders and leave some leading between adjacent rows.
export const OCR_BAND_ASCENT = 0.75;
const MAX_LINE_FILL = 0.9;

function rowSpacing(row: IOcrRow, neighbor: IOcrRow | undefined) {
    if (!neighbor || neighbor.right <= row.left || neighbor.left >= row.right) {
        return Infinity;
    }
    const distance = Math.abs(row.baseline - neighbor.baseline);
    // Superscripts and small baseline steps on skewed scans are not new lines.
    return distance >= 0.8 * Math.max(row.height, neighbor.height) ? distance : Infinity;
}

/** Only infer a line band for words sharing an upright baseline and size.
 * Leave individually positioned boxes, rotated text and ordinary fonts alone. */
export function buildOcrTextLayerBands(items: IPdfTextContent['items'], fonts: ReadonlySet<string>) {
    const bands = new Map<IPdfTextItem, number>();
    if (!fonts.size) {
        return bands;
    }

    const rows: IOcrRow[] = [];
    for (const item of items) {
        if (!('str' in item) || !item.fontName || !fonts.has(item.fontName) || !item.str.trim()) {
            continue;
        }
        const [, b, c, height, x, baseline] = item.transform;
        if (b !== 0 || c !== 0 || !height || height <= 0 || x === undefined || baseline === undefined) {
            continue;
        }
        const last = rows.at(-1);
        if (last && last.baseline === baseline && last.height === height && !last.words.at(-1)?.hasEOL) {
            last.words.push(item);
            last.left = Math.min(last.left, x);
            last.right = Math.max(last.right, x + item.width);
        } else {
            rows.push({ baseline, height, words: [item], left: x, right: x + item.width });
        }
    }

    for (const [index, row] of rows.entries()) {
        if (row.words.length < 2) {
            continue;
        }
        const spacing = Math.min(rowSpacing(row, rows[index - 1]), rowSpacing(row, rows[index + 1]));
        const height = Math.min(row.height / OCR_BAND_ASCENT, spacing * MAX_LINE_FILL);
        for (const word of row.words) {
            bands.set(word, height);
        }
    }
    return bands;
}

// A metrics font gives a span one horizontal scale and one space width. Only
// share it when both edges of *every* word still land within 1/32 PDF unit.
// Stay inside the renderer's current batch, even on an unbroken line.
const WORD_EDGE_TOLERANCE = 1 / 32;
const SIMPLE_WORD = /^[\p{Script=Latin}\p{Script=Greek}\p{Script=Cyrillic}\p{Punctuation}0-9]+$/u;

export function joinOcrWords(
    items: IPdfTextContent['items'],
    start: number,
    end: number,
    first: IPdfTextItem,
    font: ILoadedPdfMetricsFont,
) {
    const [a, , , height, left, baseline] = first.transform;
    if (
        !a ||
        a < 0 ||
        !height ||
        left === undefined ||
        baseline === undefined ||
        first.hasEOL ||
        first.actualText ||
        first.dir !== 'ltr' ||
        !SIMPLE_WORD.test(first.str)
    ) {
        return null;
    }
    const initialAdvance = measureMetricsFontTextWidth(font, first.str, 1, 0);
    if (!initialAdvance || first.width <= 0) {
        return null;
    }
    const edges = [{ advance: initialAdvance, spaces: 0, x: first.width }];
    let advance = initialAdvance;
    let inkWidth = first.width;
    let width = inkWidth;
    let str = first.str;
    let last = start;
    let spaces = 0;
    for (let i = start + 1; i < end; i += 1) {
        const item = items[i]!;
        if (!('str' in item) || item.actualText || item.dir !== 'ltr' || item.fontName !== first.fontName || item.width <= 0) {
            break;
        }
        const [scale, b, c, d, x, y] = item.transform;
        if (
            !scale ||
            scale < 0 ||
            b !== 0 ||
            c !== 0 ||
            d !== height ||
            y !== baseline ||
            x === undefined ||
            Math.abs(x - left - width) > WORD_EDGE_TOLERANCE
        ) {
            break;
        }
        const space = item.str === ' ';
        if (space !== ((i - start) % 2 === 1) || (space ? item.width > height : !SIMPLE_WORD.test(item.str))) {
            break;
        }
        const em = space ? 0 : measureMetricsFontTextWidth(font, item.str, 1, 0);
        if (em === null) {
            break;
        }
        const nextWidth = x + item.width - left;
        const nextInk = inkWidth + (space ? 0 : item.width);
        const nextSpaces = spaces + Number(space);
        const scaleX = nextInk / (advance + em);
        const gap = (nextWidth - nextInk) / nextSpaces;
        if (gap <= 0 || edges.some((edge) => Math.abs(edge.advance * scaleX + edge.spaces * gap - edge.x) > WORD_EDGE_TOLERANCE)) {
            break;
        }
        advance += em;
        spaces = nextSpaces;
        width = nextWidth;
        inkWidth = nextInk;
        edges.push({ advance, spaces, x: width });
        str += item.str;
        last = i;
        if (item.hasEOL) {
            break;
        }
    }
    if (last === start) {
        return null;
    }
    const tail = items[last]!;
    const item: IPdfTextItem = {
        ...first,
        str,
        width,
        transform: [inkWidth / advance, 0, 0, height, left, baseline],
        spaceWidth: (width - inkWidth) / spaces,
        hasEOL: 'str' in tail && tail.hasEOL,
    };
    return { item, last };
}
