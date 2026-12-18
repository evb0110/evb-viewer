import type { IOcrWord } from '@contracts/shared';
import { hasRightToLeftSearchText } from '@pdf-core/pdfSearchAlgorithms';
import { canAttachWordsToCanonicalText, type IPdfPageViewBox } from '@pdf-core/pdfTextGeometry';
import { isUniformGlyphlessOcrStyle, type IPdfTextRunStyle } from '@pdf-core/pdfTextItems';

export interface IPdfPositionedTextItem {
    readonly str: string;
    readonly dir?: string | undefined;
    readonly transform?: readonly number[] | undefined;
    readonly width?: number | undefined;
    readonly height?: number | undefined;
    readonly fontName?: string | undefined;
    readonly hasEOL?: boolean | undefined;
}

export interface IPdfTextItemWordBoxResult {
    readonly words: IOcrWord[];
    readonly pageWidth: number;
    readonly pageHeight: number;
    readonly croppedText?: true;
}

export interface IPdfTextItemWordBoxBuilder {
    push(item: IPdfPositionedTextItem, style?: IPdfTextRunStyle): void;
    carryRejectedLineBreak(): void;
    finish(canonicalText: string): IPdfTextItemWordBoxResult | undefined;
}

interface IIndexedGlyphBox extends IOcrWord {
    startOffset: number;
    endOffset: number;
}

interface IRectBox {
    readonly x: number;
    readonly y: number;
    readonly width: number;
    readonly height: number;
}

interface IPendingGlyphRun {
    text: string;
    minX: number;
    minY: number;
    maxX: number;
    maxY: number;
    chars: IIndexedGlyphBox[];
    fontName: string | undefined;
    lastX: number;
    lastY: number;
    lastUx: number;
    lastUy: number;
    lastWidth: number;
    lastVerticalScale: number;
}

const SINGLE_GLYPH_RUN_PATTERN = /^\S\p{M}*$/u;
const COMBINING_MARK_PATTERN = /\p{M}/u;
const TRAILING_COMBINING_MARK_PATTERN = /\p{M}$/u;
const WHITESPACE_CHAR_PATTERN = /\s/u;
const NON_WHITESPACE_RUN_PATTERN = /\S+/gu;
const PROPORTIONAL_SPACE_ADVANCE_WEIGHT = 0.6;

function computeItemSlicePageBox(
    transform: readonly [number, number, number, number, number, number],
    width: number,
    height: number,
    startFraction: number,
    endFraction: number,
    pageBox: IPdfPageViewBox,
): IRectBox | null {
    const [a, b, c, d, e, f] = transform;
    const baselineScale = Math.hypot(a, b);
    const upScale = Math.hypot(c, d);
    if (baselineScale <= Number.EPSILON || upScale <= Number.EPSILON) {
        return null;
    }

    const ux = a / baselineScale;
    const uy = b / baselineScale;
    const vx = c / upScale;
    const vy = d / upScale;

    const alongStart = startFraction * width;
    const alongEnd = endFraction * width;
    const sx = e + ux * alongStart;
    const sy = f + uy * alongStart;
    const ex = e + ux * alongEnd;
    const ey = f + uy * alongEnd;
    const hx = vx * height;
    const hy = vy * height;

    const minX = Math.min(sx, ex, ex + hx, sx + hx);
    const maxX = Math.max(sx, ex, ex + hx, sx + hx);
    const minY = Math.min(sy, ey, ey + hy, sy + hy);
    const maxY = Math.max(sy, ey, ey + hy, sy + hy);

    const x = minX - pageBox.xMin;
    const y = pageBox.yMax - maxY;
    const boxWidth = maxX - minX;
    const boxHeight = maxY - minY;
    if (
        !Number.isFinite(x) ||
        !Number.isFinite(y) ||
        !Number.isFinite(boxWidth) ||
        !Number.isFinite(boxHeight) ||
        boxWidth <= 0 ||
        boxHeight <= 0
    ) {
        return null;
    }

    return {
        x,
        y,
        width: boxWidth,
        height: boxHeight,
    };
}

function buildCumulativeAdvanceWeights(text: string, spaceWeight: number): { cumulative: Float64Array; total: number } {
    const cumulative = new Float64Array(text.length + 1);
    let weight = 0;
    let index = 0;
    while (index < text.length) {
        cumulative[index] = weight;
        const unit = text.charCodeAt(index);
        if (unit < 0x80) {
            weight += unit === 0x20 || unit === 0x09 || unit === 0x0a || unit === 0x0d || unit === 0x0c || unit === 0x0b ? spaceWeight : 1;
            index += 1;
            continue;
        }
        const codePoint = text.codePointAt(index)!;
        const step = codePoint > 0xffff ? 2 : 1;
        const char = text.slice(index, index + step);
        if (!COMBINING_MARK_PATTERN.test(char)) {
            weight += WHITESPACE_CHAR_PATTERN.test(char) ? spaceWeight : 1;
        }
        if (step === 2) {
            cumulative[index + 1] = weight;
        }
        index += step;
    }
    cumulative[text.length] = weight;
    return { cumulative, total: weight };
}

function areAdjacentSingleGlyphs(pending: IPendingGlyphRun, nextFontName: string | undefined, nextX: number, nextY: number): boolean {
    if (pending.fontName !== nextFontName) {
        return false;
    }
    const expectedX = pending.lastX + pending.lastUx * pending.lastWidth;
    const expectedY = pending.lastY + pending.lastUy * pending.lastWidth;
    const tolerance = TRAILING_COMBINING_MARK_PATTERN.test(pending.text)
        ? Math.max(0.75, Math.abs(pending.lastVerticalScale) * 0.75)
        : Math.max(0.75, pending.lastWidth * 0.2);
    return Math.hypot(nextX - expectedX, nextY - expectedY) <= tolerance;
}

/**
 * Builds page-space word boxes directly from positioned text items
 * without interpreting the page's drawing operators.
 *
 * Vertical (`dir === 'ttb'` or `style.vertical === true`), right-to-left, and
 * degenerate/singular-transform items decline word boxes so callers retain
 * canonical D14 visible text and fall back to rendered text-layer highlights.
 */
export function createPdfTextItemWordBoxBuilder(pageBox: IPdfPageViewBox): IPdfTextItemWordBoxBuilder {
    const validPageBox =
        Number.isFinite(pageBox.xMin) &&
        Number.isFinite(pageBox.yMax) &&
        Number.isFinite(pageBox.pageWidth) &&
        Number.isFinite(pageBox.pageHeight) &&
        pageBox.pageWidth > 0 &&
        pageBox.pageHeight > 0;

    let disabled = !validPageBox;
    const words: IOcrWord[] = [];
    let pendingGlyphRun: IPendingGlyphRun | null = null;

    const disable = () => {
        disabled = true;
        pendingGlyphRun = null;
        words.length = 0;
    };

    const flushPendingGlyphRun = () => {
        const run = pendingGlyphRun;
        pendingGlyphRun = null;
        if (run === null || run.text.trim().length === 0 || run.maxX <= run.minX || run.maxY <= run.minY) {
            return;
        }
        const word: IOcrWord & { chars?: IIndexedGlyphBox[] } = {
            text: run.text,
            x: run.minX,
            y: run.minY,
            width: run.maxX - run.minX,
            height: run.maxY - run.minY,
            ...(run.chars.length > 1 ? { chars: run.chars } : {}),
        };
        words.push(word);
    };

    return {
        push(item, style) {
            if (disabled) {
                return;
            }
            if (item.dir === 'ttb' || style?.vertical === true || item.dir === 'rtl') {
                disable();
                return;
            }
            const str = item.str;
            if (str.trim().length === 0) {
                flushPendingGlyphRun();
                return;
            }
            // Search can receive a whole OCR line with one width. Splitting it
            // by character count would override the text layer's per-word positions.
            if (hasRightToLeftSearchText(str) || isUniformGlyphlessOcrStyle(style)) {
                disable();
                return;
            }

            const transform = item.transform;
            const width = item.width;
            const height = item.height;
            if (
                transform === undefined ||
                transform.length !== 6 ||
                !transform.every(Number.isFinite) ||
                typeof width !== 'number' ||
                !Number.isFinite(width) ||
                width <= 0 ||
                typeof height !== 'number' ||
                !Number.isFinite(height) ||
                height <= 0
            ) {
                disable();
                return;
            }

            const [a, b, c, d, e, f] = transform as [number, number, number, number, number, number];
            const det = a * d - b * c;
            const baselineScale = Math.hypot(a, b);
            const upScale = Math.hypot(c, d);
            if (!Number.isFinite(det) || det === 0 || baselineScale <= Number.EPSILON || upScale <= Number.EPSILON) {
                disable();
                return;
            }

            if (SINGLE_GLYPH_RUN_PATTERN.test(str)) {
                const glyphBox = computeItemSlicePageBox([a, b, c, d, e, f], width, height, 0, 1, pageBox);
                if (glyphBox === null) {
                    disable();
                    return;
                }
                const ux = a / baselineScale;
                const uy = b / baselineScale;
                if (pendingGlyphRun !== null && areAdjacentSingleGlyphs(pendingGlyphRun, item.fontName, e, f)) {
                    const startOffset = pendingGlyphRun.text.length;
                    pendingGlyphRun.text += str;
                    pendingGlyphRun.minX = Math.min(pendingGlyphRun.minX, glyphBox.x);
                    pendingGlyphRun.minY = Math.min(pendingGlyphRun.minY, glyphBox.y);
                    pendingGlyphRun.maxX = Math.max(pendingGlyphRun.maxX, glyphBox.x + glyphBox.width);
                    pendingGlyphRun.maxY = Math.max(pendingGlyphRun.maxY, glyphBox.y + glyphBox.height);
                    pendingGlyphRun.chars.push({
                        text: str,
                        ...glyphBox,
                        startOffset,
                        endOffset: pendingGlyphRun.text.length,
                    });
                    pendingGlyphRun.lastX = e;
                    pendingGlyphRun.lastY = f;
                    pendingGlyphRun.lastUx = ux;
                    pendingGlyphRun.lastUy = uy;
                    pendingGlyphRun.lastWidth = width;
                    pendingGlyphRun.lastVerticalScale = d;
                } else {
                    flushPendingGlyphRun();
                    pendingGlyphRun = {
                        text: str,
                        minX: glyphBox.x,
                        minY: glyphBox.y,
                        maxX: glyphBox.x + glyphBox.width,
                        maxY: glyphBox.y + glyphBox.height,
                        chars: [
                            {
                                text: str,
                                ...glyphBox,
                                startOffset: 0,
                                endOffset: str.length,
                            },
                        ],
                        fontName: item.fontName,
                        lastX: e,
                        lastY: f,
                        lastUx: ux,
                        lastUy: uy,
                        lastWidth: width,
                        lastVerticalScale: d,
                    };
                }
                if (item.hasEOL === true) {
                    flushPendingGlyphRun();
                }
                return;
            }

            flushPendingGlyphRun();
            const matches = Array.from(str.matchAll(NON_WHITESPACE_RUN_PATTERN));
            if (matches.length === 0) {
                return;
            }
            if (matches.length === 1 && matches[0]!.index === 0 && matches[0]![0].length === str.length) {
                const fullBox = computeItemSlicePageBox([a, b, c, d, e, f], width, height, 0, 1, pageBox);
                if (fullBox === null) {
                    disable();
                    return;
                }
                words.push({
                    text: str,
                    ...fullBox,
                });
                return;
            }

            const spaceWeight = style?.fontFamily === 'monospace' ? 1 : PROPORTIONAL_SPACE_ADVANCE_WEIGHT;
            const { cumulative, total } = buildCumulativeAdvanceWeights(str, spaceWeight);
            if (total <= 0) {
                disable();
                return;
            }
            for (const match of matches) {
                const tokenText = match[0];
                const tokenStart = match.index;
                const tokenEnd = tokenStart + tokenText.length;
                const startWeight = cumulative[tokenStart]!;
                const endWeight = cumulative[tokenEnd]!;
                if (endWeight <= startWeight) {
                    disable();
                    return;
                }
                const sliceBox = computeItemSlicePageBox(
                    [a, b, c, d, e, f],
                    width,
                    height,
                    startWeight / total,
                    endWeight / total,
                    pageBox,
                );
                if (sliceBox === null) {
                    disable();
                    return;
                }
                words.push({
                    text: tokenText,
                    ...sliceBox,
                });
            }
        },
        carryRejectedLineBreak() {
            flushPendingGlyphRun();
        },
        finish(canonicalText) {
            flushPendingGlyphRun();
            if (disabled || words.length === 0 || canonicalText.length === 0 || hasRightToLeftSearchText(canonicalText)) {
                return undefined;
            }
            const visibleWords = words.filter((word) => {
                const centerX = word.x + word.width / 2;
                const centerY = word.y + word.height / 2;
                return centerX >= 0 && centerX <= pageBox.pageWidth && centerY >= 0 && centerY <= pageBox.pageHeight;
            });
            if (!canAttachWordsToCanonicalText(canonicalText, visibleWords)) {
                return undefined;
            }
            return {
                words: visibleWords,
                pageWidth: pageBox.pageWidth,
                pageHeight: pageBox.pageHeight,
                ...(visibleWords.length < words.length ? { croppedText: true as const } : {}),
            };
        },
    };
}
