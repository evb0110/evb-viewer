import type {IOcrStructuredLine, IOcrStructuredPageLayer, TOcrAffine} from '@contracts/ocrStructuredPageLayer';
import type {TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';

/**
 * Overlap thresholds for treating a candidate word box as already covered by
 * painted text (or an existing EVB OCR word box): either at least 35% of the
 * candidate's area is covered by the sum of overlapping boxes (handles a single
 * OCR word spanning adjacent character boxes such as a math formula), or at
 * least 50% of the smaller box overlaps any single reference box.
 */
const OVERLAP_TOTAL_COVERAGE_THRESHOLD = 0.35;
const OVERLAP_MIN_AREA_THRESHOLD = 0.5;

function boxArea(box: TPdfOcrNormalizedBox) {
    return Math.max(0, box[2] - box[0]) * Math.max(0, box[3] - box[1]);
}

function intersectionArea(a: TPdfOcrNormalizedBox, b: TPdfOcrNormalizedBox) {
    const width = Math.min(a[2], b[2]) - Math.max(a[0], b[0]);
    if (width <= 0) {
        return 0;
    }
    const height = Math.min(a[3], b[3]) - Math.max(a[1], b[1]);
    return height > 0 ? width * height : 0;
}

function isBoxCoveredByAny(candidate: TPdfOcrNormalizedBox, references: readonly TPdfOcrNormalizedBox[]) {
    const candidateArea = boxArea(candidate);
    if (candidateArea <= 0 || references.length === 0) {
        return false;
    }
    let totalIntersection = 0;
    for (const reference of references) {
        const overlap = intersectionArea(candidate, reference);
        if (overlap <= 0) {
            continue;
        }
        const referenceArea = boxArea(reference);
        const minArea = Math.min(candidateArea, referenceArea);
        if (minArea > 0 && overlap / minArea >= OVERLAP_MIN_AREA_THRESHOLD) {
            return true;
        }
        totalIntersection += overlap;
        if (totalIntersection / candidateArea >= OVERLAP_TOTAL_COVERAGE_THRESHOLD) {
            return true;
        }
    }
    return false;
}

function clampUnitBox(left: number, top: number, right: number, bottom: number): TPdfOcrNormalizedBox | null {
    const x1 = Math.max(0, Math.min(1, Math.min(left, right)));
    const y1 = Math.max(0, Math.min(1, Math.min(top, bottom)));
    const x2 = Math.max(0, Math.min(1, Math.max(left, right)));
    const y2 = Math.max(0, Math.min(1, Math.max(top, bottom)));
    if (!Number.isFinite(x1) || !Number.isFinite(y1) || !Number.isFinite(x2) || !Number.isFinite(y2)) {
        return null;
    }
    return x2 > x1 && y2 > y1 ? [x1, y1, x2, y2] : null;
}

function mapLayerWordToNormalizedBox(
    bbox: readonly [number, number, number, number],
    rasterWidthPx: number,
    rasterHeightPx: number,
    preprocessInverse: TOcrAffine | undefined,
    renderedWidthPx = rasterWidthPx,
    renderedHeightPx = rasterHeightPx,
): TPdfOcrNormalizedBox | null {
    if (!(rasterWidthPx > 0 && rasterHeightPx > 0 && renderedWidthPx > 0 && renderedHeightPx > 0)) {
        return null;
    }
    const [left, top, right, bottom] = bbox;
    if (preprocessInverse === undefined) {
        return clampUnitBox(left / rasterWidthPx, top / rasterHeightPx, right / rasterWidthPx, bottom / rasterHeightPx);
    }
    const [a, b, c, d, e, f] = preprocessInverse;
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const [x, y] of [
        [left, top],
        [right, top],
        [left, bottom],
        [right, bottom],
    ] as const) {
        const px = a * x + c * y + e;
        const py = b * x + d * y + f;
        minX = Math.min(minX, px);
        minY = Math.min(minY, py);
        maxX = Math.max(maxX, px);
        maxY = Math.max(maxY, py);
    }
    return clampUnitBox(minX / renderedWidthPx, minY / renderedHeightPx, maxX / renderedWidthPx, maxY / renderedHeightPx);
}

/**
 * Drops OCR words whose displayed-page box overlaps existing painted text so
 * hybrid scanned pages keep their native painted text without duplicating it.
 */
export function filterOcrLayerPaintedWords(
    layer: IOcrStructuredPageLayer,
    paintedBoxes: readonly TPdfOcrNormalizedBox[] | undefined,
): IOcrStructuredPageLayer {
    if (paintedBoxes === undefined || paintedBoxes.length === 0) {
        return layer;
    }
    const blocks: Array<IOcrStructuredPageLayer['blocks'][number]> = [];
    for (const block of layer.blocks) {
        const lines: IOcrStructuredLine[] = [];
        for (const line of block.lines) {
            const words = line.words.filter((word) => {
                const normalized = mapLayerWordToNormalizedBox(
                    word.bbox,
                    layer.rasterWidthPx,
                    layer.rasterHeightPx,
                    layer.preprocessInverse,
                    layer.renderedWidthPx,
                    layer.renderedHeightPx,
                );
                return normalized === null || !isBoxCoveredByAny(normalized, paintedBoxes);
            });
            if (words.length > 0) {
                lines.push({...line, words: words.map((word) => ({...word, spaceAfter: true}))});
            }
        }
        if (lines.length > 0) {
            blocks.push({...block, lines});
        }
    }
    const lastWord = blocks.at(-1)?.lines.at(-1)?.words.at(-1);
    if (lastWord) {
        lastWord.spaceAfter = false;
    }
    return {
        ...layer,
        blocks,
    };
}

const PDFTOTEXT_PAGE_RE = /<page\s+width="([^"]+)"\s+height="([^"]+)"(?:\s*\/>|>([\s\S]*?)<\/page>)/gu;
const PDFTOTEXT_WORD_RE = /<word\s+xMin="([^"]+)"\s+yMin="([^"]+)"\s+xMax="([^"]+)"\s+yMax="([^"]+)">([\s\S]*?)<\/word>/gu;

/**
 * Parses `pdftotext -cropbox -bbox` XML output into one normalized box list per
 * page in document order. Poppler emits rotated word coordinates against
 * unrotated `<page width height>` attributes, so quarter-turned pages swap the
 * page dimensions before normalizing.
 */
export function parsePdftotextBboxPages(
    xml: string,
    expectedPageCount: number,
    pageRotations?: readonly number[],
): TPdfOcrNormalizedBox[][] {
    const pages: TPdfOcrNormalizedBox[][] = [];
    for (const pageMatch of xml.matchAll(PDFTOTEXT_PAGE_RE)) {
        const pageIndex = pages.length;
        const width = Number(pageMatch[1]);
        const height = Number(pageMatch[2]);
        const rotation = (((pageRotations?.[pageIndex] ?? 0) % 360) + 360) % 360;
        const quarterTurn = rotation === 90 || rotation === 270;
        const displayedWidth = quarterTurn ? height : width;
        const displayedHeight = quarterTurn ? width : height;
        const body = pageMatch[3] ?? '';
        const boxes: TPdfOcrNormalizedBox[] = [];
        if (Number.isFinite(displayedWidth) && displayedWidth > 0 && Number.isFinite(displayedHeight) && displayedHeight > 0) {
            for (const wordMatch of body.matchAll(PDFTOTEXT_WORD_RE)) {
                if ((wordMatch[5] ?? '').trim().length === 0) {
                    continue;
                }
                const box = clampUnitBox(
                    Number(wordMatch[1]) / displayedWidth,
                    Number(wordMatch[2]) / displayedHeight,
                    Number(wordMatch[3]) / displayedWidth,
                    Number(wordMatch[4]) / displayedHeight,
                );
                if (box !== null) {
                    boxes.push(box);
                }
            }
        }
        pages.push(boxes);
    }
    while (pages.length < expectedPageCount) {
        pages.push([]);
    }
    return pages.slice(0, expectedPageCount);
}

const DEFAULT_PDFJS_FONT_ASCENT = 0.8;

interface IPdfjsTextStyleLike {
    vertical?: boolean;
    ascent?: number;
    descent?: number;
}

interface IPdfjsTextItemLike {
    str: string;
    dir?: string;
    fontName?: string;
    hasEOL?: boolean;
    transform?: readonly number[];
    width?: number;
    height?: number;
}

interface IPdfjsTextPageLike {
    getViewport(params: {scale: number}): {width: number; height: number; transform?: readonly number[]};
    getTextContent(): Promise<{items: readonly unknown[]; styles?: Readonly<Record<string, IPdfjsTextStyleLike>>}>;
}

function isPdfjsTextItem(item: unknown): item is IPdfjsTextItemLike {
    return typeof item === 'object' && item !== null && 'str' in item && typeof (item as {str: unknown}).str === 'string';
}

function finitePositive(value: number | undefined): number | undefined {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : undefined;
}

function finiteMetric(value: number | undefined): number | undefined {
    return typeof value === 'number' && Number.isFinite(value) ? value : undefined;
}

/**
 * Reads a PDF.js page's text and normalized displayed-page text-item boxes in
 * one `getTextContent()` call, matching desktop's `pdftotext` + `-cropbox -bbox`.
 * Returns `boxes: undefined` when viewport projection metadata is unavailable.
 */
export async function extractPdfjsPageTextAndBoxes(page: IPdfjsTextPageLike): Promise<{
    text: string;
    boxes: TPdfOcrNormalizedBox[] | undefined;
}> {
    const viewport = page.getViewport({scale: 1});
    const content = await page.getTextContent();
    const parts: string[] = [];
    const transform = Array.isArray(viewport.transform) && viewport.transform.length >= 6 ? viewport.transform : undefined;
    const [va, vb, vc, vd, ve, vf] = transform ?? [];
    const vw = viewport.width;
    const vh = viewport.height;
    const canProject =
        vw > 0 &&
        vh > 0 &&
        va !== undefined &&
        vb !== undefined &&
        vc !== undefined &&
        vd !== undefined &&
        ve !== undefined &&
        vf !== undefined;
    const boxes: TPdfOcrNormalizedBox[] | undefined = canProject ? [] : undefined;

    for (const item of content.items) {
        if (!isPdfjsTextItem(item)) {
            continue;
        }
        parts.push(`${item.str}${item.hasEOL ? '\n' : ''}`);
        if (boxes === undefined || item.str.trim().length === 0 || !item.transform || item.transform.length < 6) {
            continue;
        }
        const [ta, tb, tc, td, te, tf] = item.transform as [number, number, number, number, number, number];
        const sx = Math.hypot(ta, tb);
        const sy = Math.hypot(tc, td);
        const style = item.fontName !== undefined ? content.styles?.[item.fontName] : undefined;
        const vertical = style?.vertical === true || item.dir === 'ttb';
        const advance = vertical ? (finitePositive(item.height) ?? (sy || sx)) : (finitePositive(item.width) ?? sx);
        const cross = vertical ? (finitePositive(item.width) ?? (sx || sy)) : (finitePositive(item.height) ?? (sy || sx));
        if (!(advance > 0 && cross > 0)) {
            continue;
        }
        const rawAscent = finiteMetric(style?.ascent);
        const rawDescent = finiteMetric(style?.descent);
        const ascent = rawAscent ?? (rawDescent !== undefined ? 1 + rawDescent : DEFAULT_PDFJS_FONT_ASCENT);
        const descent = rawDescent ?? ascent - 1;
        const [crossMin, crossMax] =
            Math.abs(ascent - descent) > 0.05 ? [Math.min(descent, ascent) * cross, Math.max(descent, ascent) * cross] : [0, cross];
        const baseUx = sx > 0 ? ta / sx : 1;
        const baseUy = sx > 0 ? tb / sx : 0;
        // Match PDF.js TextLayer and pdfjsTextItems.ts: vertical runs advance 90° CW from the baseline.
        const ux = vertical ? baseUy : baseUx;
        const uy = vertical ? -baseUx : baseUy;
        const vx = vertical ? baseUx : sy > 0 ? tc / sy : -baseUy;
        const vy = vertical ? baseUy : sy > 0 ? td / sy : baseUx;
        let minX = Infinity;
        let minY = Infinity;
        let maxX = -Infinity;
        let maxY = -Infinity;
        for (const [along, across] of [
            [0, crossMin],
            [advance, crossMin],
            [0, crossMax],
            [advance, crossMax],
        ] as const) {
            const x = te + ux * along + vx * across;
            const y = tf + uy * along + vy * across;
            const dx = va! * x + vc! * y + ve!;
            const dy = vb! * x + vd! * y + vf!;
            minX = Math.min(minX, dx);
            minY = Math.min(minY, dy);
            maxX = Math.max(maxX, dx);
            maxY = Math.max(maxY, dy);
        }
        const box = clampUnitBox(minX / vw, minY / vh, maxX / vw, maxY / vh);
        if (box !== null) {
            boxes.push(box);
        }
    }
    return {text: parts.join(''), boxes};
}

/**
 * Probes a PDF.js page's text and normalized boxes for classification; failure
 * returns `unavailableText` so the page is never misclassified as empty.
 */
export async function probePdfjsPageTextAndBoxes(
    page: IPdfjsTextPageLike | null,
    unavailableText: string,
): Promise<{
    text: string;
    boxes: TPdfOcrNormalizedBox[] | undefined;
}> {
    if (page === null) {
        return {text: unavailableText, boxes: undefined};
    }
    try {
        return await extractPdfjsPageTextAndBoxes(page);
    } catch {
        return {text: unavailableText, boxes: undefined};
    }
}
