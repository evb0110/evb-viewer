import type { IPdfTextContent, IPdfTextItem } from '@app/types/pdfDocument';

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
