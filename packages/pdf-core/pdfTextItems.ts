import type { IPdfPageViewBox } from '@pdf-core/pdfTextGeometry';

interface IPdfTextRunGeometry {
    str: string;
    transform: readonly number[];
    width: number;
    height: number;
}

export interface IPdfTextRunStyle {
    fontFamily?: string | undefined;
    vertical?: boolean | undefined;
    ascent?: number | undefined;
    descent?: number | undefined;
    charWidths?: Readonly<Record<string, number>> | undefined;
}

/**
 * The extractor reorders each bidirectional text chunk independently. The
 * EVB OCR layer emits one positioned glyph per chunk to preserve logical word
 * order. Reordering still affects spaces and combining marks.
 *
 * - A combining mark comes before its letter, as in `ַה` for `הַ`.
 * - A leading space can land after the first letter, as in `ا ` for ` ا`.
 * - The extractor can turn a combining mark's advance into a space that
 *   splits a word, as in `הַ`, ` `, `קְ`.
 *
 * Mirrored glyphs advance leftwards. The space repairs apply only to those
 * glyphs so that visual-order text keeps its intended reversal.
 *
 * Search text and the search highlight's map of the rendered text layer both
 * undo the changes here. A caller with glyph geometry proves that two glyphs
 * touch; the text layer has only each glyph's mirroring and treats
 * neighbouring glyphs as touching, as its contiguous text already does.
 */
export interface IPositionedPdfTextItem {
    text: string;
    /** The item's extracted direction, `ltr`, `rtl` or `ttb`. */
    dir: string;
    separatorAfter?: 'line' | 'none';
    transform?: readonly number[];
    width?: number;
    fontName?: string;
    /** Whether the glyph is drawn mirrored, for a caller without `transform`. */
    mirrored?: boolean;
}

/** Puts the combining marks moved by bidi reordering before a right-to-left letter back after it. */
export function restorePdfCombiningMarkOrder(text: string, direction: string) {
    if (direction !== 'rtl') {
        return text;
    }
    return text.replace(/^(\p{M}+)([^\p{M}])/u, '$2$1');
}

/** One drawn glyph: a single character and the marks drawn on it. */
function isPdfGlyphRun(text: string) {
    return /^\s*\S\p{M}*$/u.test(text);
}

function hasGlyphGeometry(item: IPositionedPdfTextItem) {
    return item.transform !== undefined && item.width !== undefined;
}

/** A logical-order right-to-left glyph: mirrored, so it advances leftwards. */
function isLogicalOrderRtlGlyph(item: IPositionedPdfTextItem) {
    const [a = 1, b = 0, c = 0, d = 1] = item.transform ?? [];
    return item.dir === 'rtl' && (item.transform ? a * d - b * c < 0 : item.mirrored === true);
}

/**
 * Whether `current` is drawn where `previous` ends, in the same font. Items
 * without geometry are taken to touch.
 */
function areAdjacentPdfGlyphs(previous: IPositionedPdfTextItem, previousText: string, current: IPositionedPdfTextItem) {
    if (previous.separatorAfter === 'line') {
        return false;
    }
    if (!hasGlyphGeometry(previous) || !hasGlyphGeometry(current)) {
        return true;
    }
    if (previous.fontName !== current.fontName || !Number.isFinite(previous.width) || !Number.isFinite(current.width)) {
        return false;
    }
    const [a, b, , previousVerticalScale, previousX, previousY] = previous.transform!;
    const currentX = current.transform![4];
    const currentY = current.transform![5];
    if (
        a === undefined ||
        b === undefined ||
        previousX === undefined ||
        previousY === undefined ||
        currentX === undefined ||
        currentY === undefined ||
        previousVerticalScale === undefined
    ) {
        return false;
    }
    const scale = Math.hypot(a, b);
    if (!Number.isFinite(scale) || scale <= Number.EPSILON) {
        return false;
    }
    const expectedX = previousX + (a / scale) * previous.width!;
    const expectedY = previousY + (b / scale) * previous.width!;
    // A mark with an advance moves the next letter further than the item's width.
    const tolerance = /\p{M}$/u.test(previousText)
        ? Math.max(0.75, Math.abs(previousVerticalScale) * 0.75)
        : Math.max(0.75, previous.width! * 0.2);
    return Math.hypot(currentX - expectedX, currentY - expectedY) <= tolerance;
}

/**
 * A space item inferred from a combining mark's advance, inside a word of
 * mirrored (logical-order) glyphs. Only an ordinary space qualifies, so a line
 * break stays; geometry, when present, also bounds the space's width.
 */
function isPdfMarkAdvanceSpace(
    previous: IPositionedPdfTextItem | undefined,
    previousText: string | undefined,
    item: IPositionedPdfTextItem,
    nextText: string | undefined,
) {
    return (
        /^ +$/u.test(item.text) &&
        previous !== undefined &&
        isLogicalOrderRtlGlyph(previous) &&
        previousText !== undefined &&
        /\p{M}$/u.test(previousText) &&
        nextText !== undefined &&
        isPdfGlyphRun(nextText) &&
        !/^\s/u.test(nextText) &&
        (!hasGlyphGeometry(item) || !hasGlyphGeometry(previous) || item.width! <= Math.max(0.75, previous.width! * 1.25))
    );
}

/**
 * Each item's text in logical order: marks after their letter, a word's
 * leading space before it, and `''` for an inferred space inside a word.
 * The result has one entry per item, so callers keep their own item offsets.
 */
export function restorePdfRtlItemTexts(items: readonly IPositionedPdfTextItem[]) {
    const texts = items.map((item) => restorePdfCombiningMarkOrder(item.text, item.dir));
    return texts.map((text, index) => {
        const item = items[index]!;
        const next = items[index + 1];
        const nextText = texts[index + 1];
        if (isPdfMarkAdvanceSpace(items[index - 1], texts[index - 1], item, nextText)) {
            return '';
        }
        const [, glyph, space] = (isLogicalOrderRtlGlyph(item) ? /^(\S\p{M}*)(\s+)$/u.exec(text) : null) ?? [];
        if (
            glyph !== undefined &&
            space !== undefined &&
            next !== undefined &&
            nextText !== undefined &&
            isPdfGlyphRun(nextText) &&
            !/^\s/u.test(nextText) &&
            areAdjacentPdfGlyphs(item, text, next)
        ) {
            return `${space}${glyph}`;
        }
        return text;
    });
}

export interface IPositionedPdfGlyphMerger<TItem extends IPositionedPdfTextItem = IPositionedPdfTextItem> {
    push(item: TItem, restoredText: string): void;
    finish(): void;
}

/**
 * Shared stateful merger for positioned single-glyph runs. Both the mapped
 * array helper (`mergePositionedPdfGlyphItems`) and bounded streaming visible
 * text accumulation feed restored items through this single owner so glyph
 * adjacency and mark-advance drop rules never diverge.
 */
export function createPositionedPdfGlyphMerger<TItem extends IPositionedPdfTextItem>(
    onEmit: (item: TItem) => void,
): IPositionedPdfGlyphMerger<TItem> {
    let pending: TItem | undefined;
    let pendingIsGlyphRun = false;

    return {
        push(item, restoredText) {
            if (restoredText === '' && item.text !== '') {
                return;
            }
            const isGlyphRun = isPdfGlyphRun(restoredText);
            if (
                pending !== undefined &&
                pendingIsGlyphRun &&
                isGlyphRun &&
                !/^\s/u.test(restoredText) &&
                hasGlyphGeometry(pending) &&
                hasGlyphGeometry(item) &&
                areAdjacentPdfGlyphs(pending, pending.text, item)
            ) {
                pending = {
                    ...pending,
                    text: pending.text + restoredText,
                    separatorAfter: item.separatorAfter,
                    transform: item.transform,
                    width: item.width,
                };
                return;
            }
            if (pending !== undefined) {
                onEmit(pending);
            }
            pending = {
                ...item,
                text: restoredText,
            };
            pendingIsGlyphRun = isGlyphRun;
        },
        finish() {
            if (pending !== undefined) {
                onEmit(pending);
                pending = undefined;
                pendingIsGlyphRun = false;
            }
        },
    };
}

/**
 * The items with logical right-to-left order restored and each word's
 * positioned glyphs joined into one item, so a search assembler's item
 * separators fall only between words.
 */
export function mergePositionedPdfGlyphItems<TItem extends IPositionedPdfTextItem>(items: readonly TItem[]) {
    const texts = restorePdfRtlItemTexts(items);
    const merged: TItem[] = [];
    const merger = createPositionedPdfGlyphMerger<TItem>((item) => {
        merged.push(item);
    });
    for (let index = 0; index < items.length; index += 1) {
        merger.push(items[index]!, texts[index]!);
    }
    merger.finish();
    return merged;
}

export function pdfTextItemIntersectsBox(
    box: Pick<IPdfPageViewBox, 'xMin' | 'xMax' | 'yMin' | 'yMax'>,
    item: IPdfTextRunGeometry,
    style?: IPdfTextRunStyle,
) {
    // TextLayer may leave a single glyph unscaled, so its advance is not a bound.
    if (item.str.length === 1) {
        return true;
    }
    const transform = item.transform;
    // Missing metrics do not prove that a run is outside the visible page.
    if (transform.length !== 6 || !transform.every(Number.isFinite) || typeof style?.vertical !== 'boolean') {
        return true;
    }
    const [a, b, c, d, x, y] = transform as [number, number, number, number, number, number];
    const baselineScale = Math.hypot(a, b);
    const fontHeight = Math.hypot(c, d);
    const advance = style.vertical ? item.height : item.width;
    if (baselineScale === 0 || fontHeight === 0 || !Number.isFinite(advance) || advance <= 0) {
        return true;
    }
    // TextLayer uses atan2(b, a), adds a quarter turn for vertical fonts,
    // and uses height (not width) as the vertical run's already-scaled advance.
    const ux = (style.vertical ? b : a) / baselineScale;
    const uy = (style.vertical ? -a : b) / baselineScale;
    // Its ascent can come from browser font metrics instead of the PDF style.
    // Enclose both sides of the baseline, including outlying fallback metrics.
    const metrics = [style.ascent ?? 0, 1 + (style.descent ?? 0)];
    if (!metrics.every(Number.isFinite)) {
        return true;
    }
    const crossExtent = fontHeight * Math.max(1, ...metrics.flatMap((value) => [Math.abs(value), Math.abs(value - 1)]));
    const xRadius = Math.abs(uy) * crossExtent;
    const yRadius = Math.abs(ux) * crossExtent;
    const endX = x + ux * advance;
    const endY = y + uy * advance;
    if (![endX, endY, xRadius, yRadius].every(Number.isFinite)) {
        return true;
    }
    return (
        Math.max(x, endX) + xRadius >= box.xMin &&
        Math.min(x, endX) - xRadius <= box.xMax &&
        Math.max(y, endY) + yRadius >= box.yMin &&
        Math.min(y, endY) - yRadius <= box.yMax
    );
}

export interface IPdfTextLayerRawItem {
    readonly str: string;
    readonly dir: string;
    readonly transform: readonly number[];
    readonly width: number;
    readonly height: number;
    readonly fontName?: string | undefined;
    readonly hasEOL: boolean;
    readonly actualText?: boolean | undefined;
    readonly spaceWidth?: number | undefined;
}

export interface IPdfTextLayerMarkedContentItem {
    readonly type: string;
    readonly id?: string | undefined;
}

export type TPdfTextLayerContentItem = IPdfTextLayerRawItem | IPdfTextLayerMarkedContentItem;

export interface IPdfTextLayerContentLike<
    TItem extends TPdfTextLayerContentItem = TPdfTextLayerContentItem,
    TStyle extends IPdfTextRunStyle = IPdfTextRunStyle,
> {
    readonly items: readonly TItem[];
    readonly styles: Readonly<Record<string, TStyle>>;
    readonly lang: string | null;
}

const MIRRORED_RTL_AXIS_ALIGNMENT_MIN_DOT = 0.99;
const MIRRORED_RTL_MAX_HEIGHT_DIFF_RATIO = 0.35;
const MIRRORED_RTL_MIN_ALONG_GAP_RATIO = -0.35;
const MIRRORED_RTL_MAX_ALONG_GAP_RATIO = 2.5;
const MIRRORED_RTL_MAX_ACROSS_STEP_RATIO = 0.45;
const MIRRORED_RTL_MAX_ACROSS_DRIFT_RATIO = 1.2;
const MIRRORED_RTL_IMPLICIT_SPACE_GAP_RATIO = 0.15;
const MIRRORED_RTL_MAX_SPACE_WIDTH_DIFF_RATIO = 0.04;

function isRawTextLayerItem(item: TPdfTextLayerContentItem): item is IPdfTextLayerRawItem {
    return 'str' in item && typeof item.str === 'string';
}

function isMirroredNonVerticalTextLayerItem(
    item: TPdfTextLayerContentItem,
    styles?: Readonly<Record<string, IPdfTextRunStyle>>,
): item is IPdfTextLayerRawItem {
    if (!isRawTextLayerItem(item)) {
        return false;
    }
    const { transform } = item;
    if (!Array.isArray(transform) || transform.length !== 6 || !transform.every(Number.isFinite)) {
        return false;
    }
    if (item.fontName && styles?.[item.fontName]?.vertical) {
        return false;
    }
    const [a, b, c, d] = transform as [number, number, number, number, number, number];
    return a * d - b * c < 0;
}

function toPdfTextItem(item: IPdfTextLayerRawItem): IPositionedPdfTextItem {
    return {
        text: item.str,
        dir: item.dir,
        separatorAfter: item.hasEOL ? 'line' : 'none',
        transform: item.transform,
        width: item.width,
        ...(item.fontName !== undefined ? { fontName: item.fontName } : {}),
    };
}

interface IMirroredRtlCoalesceRun<TItem extends IPdfTextLayerRawItem> {
    readonly items: TItem[];
    readonly fontName: string | undefined;
    readonly ux: number;
    readonly uy: number;
    readonly fontHeight: number;
    readonly startX: number;
    readonly startY: number;
    text: string;
    lastItem: TItem;
    lastRestoredText: string;
    lastX: number;
    lastY: number;
    lastEndX: number;
    lastEndY: number;
    minAcross: number;
    maxAcross: number;
    maxFontHeight: number;
    hasRtlDir: boolean;
    hasEOL: boolean;
    minSpaceWidth: number;
    maxSpaceWidth: number;
    spaceWidthSum: number;
    spaceWidthCount: number;
}

function resolvePositiveSpaceWidth(value: number | undefined): number | null {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : null;
}

function recordRunSpaceWidth<TItem extends IPdfTextLayerRawItem>(run: IMirroredRtlCoalesceRun<TItem>, width: number): void {
    run.minSpaceWidth = Math.min(run.minSpaceWidth, width);
    run.maxSpaceWidth = Math.max(run.maxSpaceWidth, width);
    run.spaceWidthSum += width;
    run.spaceWidthCount += 1;
}

function emitMirroredRtlRun<TItem extends IPdfTextLayerRawItem>(run: IMirroredRtlCoalesceRun<TItem>, output: TPdfTextLayerContentItem[]) {
    if (!run.hasRtlDir) {
        output.push(...run.items);
        return;
    }
    const first = run.items[0]!;
    const [firstA, firstB, firstC, firstD] = first.transform as [number, number, number, number, number, number];
    const ax = -run.uy;
    const ay = run.ux;
    const midAcrossOffset = (run.minAcross + run.maxAcross) * 0.5;
    const totalAlong = (run.lastEndX - run.startX) * run.ux + (run.lastEndY - run.startY) * run.uy;
    const originX = run.startX + run.ux * totalAlong + ax * midAcrossOffset;
    const originY = run.startY + run.uy * totalAlong + ay * midAcrossOffset;
    const totalWidth = Math.max(run.lastItem.width, (run.startX - run.lastEndX) * -run.ux + (run.startY - run.lastEndY) * -run.uy);
    const mergedSpaceWidth = run.spaceWidthCount > 0 ? run.spaceWidthSum / run.spaceWidthCount : undefined;
    output.push({
        ...first,
        str: run.text,
        dir: 'rtl',
        transform: [-firstA, -firstB, firstC, firstD, originX, originY],
        width: totalWidth,
        height: run.maxFontHeight,
        hasEOL: run.hasEOL,
        ...(mergedSpaceWidth !== undefined ? { spaceWidth: mergedSpaceWidth } : {}),
    });
}

function coalesceMirroredRtlRawSlice<TItem extends IPdfTextLayerRawItem>(
    slice: readonly TItem[],
    styles: Readonly<Record<string, IPdfTextRunStyle>> | undefined,
    output: TPdfTextLayerContentItem[],
) {
    const adapterItems = slice.map(toPdfTextItem);
    const restoredTexts = restorePdfRtlItemTexts(adapterItems);
    let activeRun: IMirroredRtlCoalesceRun<TItem> | null = null;
    let hasPendingSpace = false;
    let pendingSpaceItem: TItem | null = null;

    const flushRun = (forceEOL = false) => {
        if (!activeRun) {
            hasPendingSpace = false;
            pendingSpaceItem = null;
            return;
        }
        if (forceEOL) {
            activeRun.hasEOL = true;
        }
        emitMirroredRtlRun(activeRun, output);
        activeRun = null;
        hasPendingSpace = false;
        pendingSpaceItem = null;
    };

    const canContinueRunAt = (
        run: IMirroredRtlCoalesceRun<TItem>,
        candidate: TItem,
    ): { canJoin: boolean; alongDelta: number; acrossFromStart: number; ux: number; uy: number; fontHeight: number } | null => {
        if (!isMirroredNonVerticalTextLayerItem(candidate, styles)) {
            return null;
        }
        const [a, b, c, d, x, y] = candidate.transform as [number, number, number, number, number, number];
        const scale = Math.hypot(a, b);
        const fontHeight = Math.hypot(c, d);
        if (!Number.isFinite(scale) || scale <= Number.EPSILON || !Number.isFinite(fontHeight) || fontHeight <= Number.EPSILON) {
            return null;
        }
        const ux = a / scale;
        const uy = b / scale;
        const maxHeight = Math.max(fontHeight, run.fontHeight);
        const axisDot = run.ux * ux + run.uy * uy;
        const heightDiffRatio = Math.abs(fontHeight - run.fontHeight) / maxHeight;
        const alongDelta = (x - run.lastEndX) * run.ux + (y - run.lastEndY) * run.uy;
        const acrossStep = (x - run.lastX) * -run.uy + (y - run.lastY) * run.ux;
        const acrossFromStart = (x - run.startX) * -run.uy + (y - run.startY) * run.ux;
        const canJoin =
            run.fontName === candidate.fontName &&
            axisDot >= MIRRORED_RTL_AXIS_ALIGNMENT_MIN_DOT &&
            heightDiffRatio <= MIRRORED_RTL_MAX_HEIGHT_DIFF_RATIO &&
            alongDelta >= MIRRORED_RTL_MIN_ALONG_GAP_RATIO * run.fontHeight &&
            alongDelta <= MIRRORED_RTL_MAX_ALONG_GAP_RATIO * run.fontHeight &&
            Math.abs(acrossStep) <= MIRRORED_RTL_MAX_ACROSS_STEP_RATIO * run.fontHeight &&
            Math.abs(acrossFromStart) <= MIRRORED_RTL_MAX_ACROSS_DRIFT_RATIO * run.fontHeight;
        return { canJoin, alongDelta, acrossFromStart, ux, uy, fontHeight };
    };

    for (let index = 0; index < slice.length; index += 1) {
        const item = slice[index]!;
        const restored = restoredTexts[index]!;

        // Dropped mark-advance space inside a mirrored RTL word.
        if (restored === '' && item.str !== '') {
            if (item.hasEOL) {
                flushRun(true);
            }
            continue;
        }

        // Empty EOL marker emitted by the extractor between mirrored lines (or
        // spuriously between words on a slightly sloped mirrored RTL line).
        if (item.str === '' && item.hasEOL) {
            if (activeRun) {
                const probe = canContinueRunAt(activeRun, item);
                if (probe?.canJoin && probe.alongDelta >= 0) {
                    hasPendingSpace = true;
                } else {
                    flushRun(true);
                }
            } else {
                output.push(item);
            }
            continue;
        }

        if (!isMirroredNonVerticalTextLayerItem(item, styles)) {
            flushRun();
            output.push(item);
            continue;
        }

        if (/^ +$/u.test(restored)) {
            if (activeRun) {
                const wsWidth = resolvePositiveSpaceWidth(item.width);
                const spaceTolerance = activeRun.fontHeight * MIRRORED_RTL_MAX_SPACE_WIDTH_DIFF_RATIO;
                if (
                    activeRun.spaceWidthCount > 0 &&
                    wsWidth !== null &&
                    (Math.abs(wsWidth - activeRun.minSpaceWidth) > spaceTolerance ||
                        Math.abs(wsWidth - activeRun.maxSpaceWidth) > spaceTolerance)
                ) {
                    // Preserve non-uniform justified gaps as a run boundary so each
                    // gap keeps its own spacing correction in the text layer.
                    flushRun();
                    output.push(item);
                    continue;
                }
                hasPendingSpace = true;
                pendingSpaceItem = item;
                if (item.hasEOL) {
                    flushRun(true);
                }
            } else {
                output.push(item);
            }
            continue;
        }

        if (restored.length === 0) {
            if (item.hasEOL) {
                flushRun(true);
            }
            continue;
        }

        const [a, b, c, d, x, y] = item.transform as [number, number, number, number, number, number];
        const scale = Math.hypot(a, b);
        const fontHeight = Math.hypot(c, d);
        if (!Number.isFinite(scale) || scale <= Number.EPSILON || !Number.isFinite(fontHeight) || fontHeight <= Number.EPSILON) {
            flushRun();
            output.push(item);
            continue;
        }
        const ux = a / scale;
        const uy = b / scale;
        const width = Number.isFinite(item.width) && item.width >= 0 ? item.width : 0;
        const endX = x + ux * width;
        const endY = y + uy * width;

        const continuation = activeRun ? canContinueRunAt(activeRun, item) : null;
        if (activeRun && continuation?.canJoin) {
            const { alongDelta, acrossFromStart } = continuation;
            const needsSpace =
                !activeRun.text.endsWith(' ') &&
                !restored.startsWith(' ') &&
                (hasPendingSpace ||
                    (!areAdjacentPdfGlyphs(toPdfTextItem(activeRun.lastItem), activeRun.lastRestoredText, adapterItems[index]!) &&
                        alongDelta > Math.max(1, activeRun.fontHeight * MIRRORED_RTL_IMPLICIT_SPACE_GAP_RATIO)));
            const candidateSpaceWidth = resolvePositiveSpaceWidth(item.spaceWidth);
            const hasSpaceMetrics = activeRun.spaceWidthCount > 0 || candidateSpaceWidth !== null;
            const gapWidth = needsSpace
                ? (resolvePositiveSpaceWidth(pendingSpaceItem?.width) ?? (alongDelta > 0 ? alongDelta : null))
                : null;
            let hasConflictingSpaceWidth = false;
            if (hasSpaceMetrics) {
                const minW = Math.min(
                    activeRun.minSpaceWidth,
                    candidateSpaceWidth ?? Number.POSITIVE_INFINITY,
                    gapWidth ?? Number.POSITIVE_INFINITY,
                );
                const maxW = Math.max(
                    activeRun.maxSpaceWidth,
                    candidateSpaceWidth ?? Number.NEGATIVE_INFINITY,
                    gapWidth ?? Number.NEGATIVE_INFINITY,
                );
                if (maxW - minW > activeRun.fontHeight * MIRRORED_RTL_MAX_SPACE_WIDTH_DIFF_RATIO) {
                    hasConflictingSpaceWidth = true;
                }
            }
            if (!hasConflictingSpaceWidth) {
                if (needsSpace) {
                    activeRun.text += ' ';
                }
                if (hasSpaceMetrics) {
                    if (gapWidth !== null) {
                        recordRunSpaceWidth(activeRun, gapWidth);
                    }
                    if (candidateSpaceWidth !== null) {
                        recordRunSpaceWidth(activeRun, candidateSpaceWidth);
                    }
                }
                activeRun.text += restored;
                activeRun.lastItem = item;
                activeRun.lastRestoredText = restored;
                activeRun.lastX = x;
                activeRun.lastY = y;
                activeRun.lastEndX = endX;
                activeRun.lastEndY = endY;
                activeRun.minAcross = Math.min(activeRun.minAcross, acrossFromStart);
                activeRun.maxAcross = Math.max(activeRun.maxAcross, acrossFromStart);
                activeRun.maxFontHeight = Math.max(activeRun.maxFontHeight, fontHeight);
                activeRun.hasRtlDir = activeRun.hasRtlDir || item.dir === 'rtl';
                activeRun.items.push(item);
                hasPendingSpace = false;
                pendingSpaceItem = null;
                if (item.hasEOL) {
                    flushRun(true);
                }
                continue;
            }
            const preservedSpaceItem = pendingSpaceItem;
            flushRun();
            if (preservedSpaceItem) {
                output.push(preservedSpaceItem);
            }
        } else {
            flushRun();
        }
        const initialText = restored.replace(/^ +/u, '');
        const initialSpaceWidth = resolvePositiveSpaceWidth(item.spaceWidth);
        activeRun = {
            items: [item],
            fontName: item.fontName,
            ux,
            uy,
            fontHeight,
            startX: x,
            startY: y,
            text: initialText.length > 0 ? initialText : restored,
            lastItem: item,
            lastRestoredText: restored,
            lastX: x,
            lastY: y,
            lastEndX: endX,
            lastEndY: endY,
            minAcross: 0,
            maxAcross: 0,
            maxFontHeight: fontHeight,
            hasRtlDir: item.dir === 'rtl',
            hasEOL: item.hasEOL,
            minSpaceWidth: initialSpaceWidth ?? Number.POSITIVE_INFINITY,
            maxSpaceWidth: initialSpaceWidth ?? Number.NEGATIVE_INFINITY,
            spaceWidthSum: initialSpaceWidth ?? 0,
            spaceWidthCount: initialSpaceWidth !== null ? 1 : 0,
        };
        if (item.hasEOL) {
            flushRun(true);
        }
    }

    flushRun();
}

/**
 * Coalesces mirrored single-glyph right-to-left runs (as emitted by EVB's OCR
 * PDF layer to keep combining marks with their letters) into unified
 * positive-scale `dir="rtl"` line items before `TextLayer` renders them.
 *
 * Non-mirrored LTR and visual-order RTL text passes through unchanged.
 */
export function coalesceMirroredRtlTextLayerItems<TItem extends TPdfTextLayerContentItem>(
    items: readonly TItem[],
    styles?: Readonly<Record<string, IPdfTextRunStyle>>,
): TItem[] {
    let hasMirroredRtl = false;
    for (const item of items) {
        if (isMirroredNonVerticalTextLayerItem(item, styles) && item.dir === 'rtl') {
            hasMirroredRtl = true;
            break;
        }
    }
    if (!hasMirroredRtl) {
        return items as TItem[];
    }

    const output: TPdfTextLayerContentItem[] = [];
    let rawSlice: IPdfTextLayerRawItem[] = [];
    const flushRawSlice = () => {
        if (rawSlice.length === 0) {
            return;
        }
        coalesceMirroredRtlRawSlice(rawSlice, styles, output);
        rawSlice = [];
    };

    for (const item of items) {
        if (isRawTextLayerItem(item)) {
            rawSlice.push(item);
        } else {
            flushRawSlice();
            output.push(item);
        }
    }
    flushRawSlice();
    return output as TItem[];
}

export function coalesceMirroredRtlTextContent<TContent extends IPdfTextLayerContentLike>(content: TContent): TContent {
    const coalesced = coalesceMirroredRtlTextLayerItems(content.items, content.styles);
    if (coalesced === content.items) {
        return content;
    }
    return {
        ...content,
        items: coalesced,
    };
}

const INLINE_COALESCE_MIN_AXIS_DOT = 0.999;
const INLINE_COALESCE_MAX_HEIGHT_DIFF_RATIO = 0.1;
const INLINE_COALESCE_MAX_HORIZ_SCALE_DIFF_RATIO = 0.005;
const INLINE_COALESCE_MAX_ACROSS_RATIO = 0.25;
const INLINE_COALESCE_MAX_SPACE_WIDTH_RATIO = 1.25;
const INLINE_COALESCE_MAX_SPACE_DIFF_RATIO = 0.35;
const INLINE_COALESCE_MAX_JOIN_GAP_RATIO = 0.2;
const INLINE_COALESCE_MIN_JOIN_GAP_RATIO = -0.15;

const GLYPHLESS_OCR_FONT_ADVANCE = 500;

/**
 * Identifies Tesseract / OCRmyPDF / EVB invisible GlyphlessFont styles
 * (`ascent ≈ 1.0`, `descent ≈ -0.001`, every positive glyph advance `=== 500`).
 * Search omits character advances, so require the reader's monospace family
 * alongside the distinctive vertical metrics in that projection. Ordinary
 * monospace fonts such as Courier have deeper descenders.
 */
export function isUniformGlyphlessOcrStyle(style: IPdfTextRunStyle | undefined): boolean {
    if (!style || style.vertical === true) {
        return false;
    }
    const { ascent, descent } = style;
    if (typeof ascent !== 'number' || typeof descent !== 'number' || ascent < 0.99 || ascent > 1.01 || descent < -0.005 || descent > 0) {
        return false;
    }
    if (!style.charWidths) {
        return style.fontFamily === 'monospace';
    }
    let positiveCount = 0;
    for (const width of Object.values(style.charWidths)) {
        if (!Number.isFinite(width) || width <= 0) {
            continue;
        }
        if (width !== GLYPHLESS_OCR_FONT_ADVANCE) {
            return false;
        }
        positiveCount += 1;
    }
    return positiveCount > 0;
}

interface ICoalescedInlineRun {
    firstItem: IPdfTextLayerRawItem;
    fontName: string;
    dir: string;
    ux: number;
    uy: number;
    horizScale: number;
    fontHeight: number;
    startX: number;
    startY: number;
    endX: number;
    endY: number;
    text: string;
    minSpaceWidth: number;
    maxSpaceWidth: number;
    spaceWidthSum: number;
    spaceWidthCount: number;
    hasEOL: boolean;
    mergedCount: number;
}

function isCoalesceableInlineItem(item: TPdfTextLayerContentItem, inlineFonts: ReadonlySet<string>): item is IPdfTextLayerRawItem {
    if (!isRawTextLayerItem(item) || item.actualText === true || !item.fontName || !inlineFonts.has(item.fontName)) {
        return false;
    }
    const [a, b, c, d] = item.transform;
    if (a === undefined || b === undefined || c === undefined || d === undefined) {
        return false;
    }
    // Leave mirrored items to the dedicated mirrored-RTL coalescer.
    if (a * d - b * c < 0) {
        return false;
    }
    return true;
}

function coalesceInlineTextLayerSlice(
    slice: readonly IPdfTextLayerRawItem[],
    inlineFonts: ReadonlySet<string>,
    output: TPdfTextLayerContentItem[],
): void {
    let active: ICoalescedInlineRun | null = null;
    let pendingSpace: IPdfTextLayerRawItem | null = null;

    const recordSpace = (run: ICoalescedInlineRun, w: number) => {
        if (!Number.isFinite(w) || w <= 0) {
            return;
        }
        run.minSpaceWidth = Math.min(run.minSpaceWidth, w);
        run.maxSpaceWidth = Math.max(run.maxSpaceWidth, w);
        run.spaceWidthSum += w;
        run.spaceWidthCount += 1;
    };

    const flush = (forceEol = false) => {
        if (active) {
            if (pendingSpace) {
                const sw = resolvePositiveSpaceWidth(pendingSpace.width);
                const spaceOk =
                    sw !== null &&
                    sw <= active.fontHeight * INLINE_COALESCE_MAX_SPACE_WIDTH_RATIO &&
                    (active.spaceWidthCount === 0 ||
                        (Math.abs(sw - active.minSpaceWidth) <= active.fontHeight * INLINE_COALESCE_MAX_SPACE_DIFF_RATIO &&
                            Math.abs(sw - active.maxSpaceWidth) <= active.fontHeight * INLINE_COALESCE_MAX_SPACE_DIFF_RATIO));
                if (spaceOk && !active.text.endsWith(' ')) {
                    active.text += pendingSpace.str;
                    const [sa, sb, , , sx, sy] = pendingSpace.transform as [number, number, number, number, number, number];
                    const sScale = Math.hypot(sa, sb) || 1;
                    active.endX = sx + (sa / sScale) * pendingSpace.width;
                    active.endY = sy + (sb / sScale) * pendingSpace.width;
                    recordSpace(active, sw);
                    active.mergedCount += 1;
                    if (pendingSpace.hasEOL) {
                        forceEol = true;
                    }
                    pendingSpace = null;
                }
            }
            const hasEOL = forceEol || active.hasEOL;
            if (active.mergedCount === 1 && !forceEol) {
                output.push(active.firstItem);
            } else {
                const totalWidth = Math.max(
                    active.firstItem.width,
                    (active.endX - active.startX) * active.ux + (active.endY - active.startY) * active.uy,
                );
                const averageSpaceWidth =
                    active.spaceWidthCount > 0 ? active.spaceWidthSum / active.spaceWidthCount : active.firstItem.spaceWidth;
                output.push({
                    ...active.firstItem,
                    str: active.text,
                    width: totalWidth,
                    hasEOL,
                    ...(averageSpaceWidth !== undefined ? { spaceWidth: averageSpaceWidth } : {}),
                });
            }
            active = null;
        }
        if (pendingSpace) {
            output.push(pendingSpace);
            pendingSpace = null;
        }
    };

    for (const item of slice) {
        if (item.str.length === 0) {
            if (item.hasEOL) {
                if (active) {
                    flush(true);
                } else {
                    output.push(item);
                }
            } else {
                output.push(item);
            }
            continue;
        }

        if (!isCoalesceableInlineItem(item, inlineFonts)) {
            flush();
            output.push(item);
            continue;
        }

        const [a, b, c, d, x, y] = item.transform as [number, number, number, number, number, number];
        const scale = Math.hypot(a, b);
        const fontHeight = Math.hypot(c, d) || scale;
        if (!Number.isFinite(scale) || scale <= Number.EPSILON || !Number.isFinite(fontHeight) || fontHeight <= Number.EPSILON) {
            flush();
            output.push(item);
            continue;
        }
        const ux = a / scale;
        const uy = b / scale;
        const width = Number.isFinite(item.width) && item.width >= 0 ? item.width : 0;

        if (item.str === ' ') {
            if (active && !pendingSpace && !active.hasEOL && item.fontName === active.fontName) {
                const dx = x - active.endX;
                const dy = y - active.endY;
                const along = dx * active.ux + dy * active.uy;
                const across = Math.abs(-dx * active.uy + dy * active.ux);
                if (
                    width > 0 &&
                    width <= active.fontHeight * INLINE_COALESCE_MAX_SPACE_WIDTH_RATIO &&
                    across <= active.fontHeight * INLINE_COALESCE_MAX_ACROSS_RATIO &&
                    along >= active.fontHeight * INLINE_COALESCE_MIN_JOIN_GAP_RATIO &&
                    along <= active.fontHeight * 0.35
                ) {
                    pendingSpace = item;
                    if (item.hasEOL) {
                        flush(true);
                    }
                    continue;
                }
            }
            flush();
            output.push(item);
            continue;
        }

        if (active && !active.hasEOL && item.fontName === active.fontName && item.dir === active.dir) {
            const axisDot = ux * active.ux + uy * active.uy;
            const heightDiff = Math.abs(fontHeight - active.fontHeight) / active.fontHeight;
            const horizScaleDiff = Math.abs(scale - active.horizScale) / active.horizScale;
            const dx = x - active.endX;
            const dy = y - active.endY;
            const along = dx * active.ux + dy * active.uy;
            const across = Math.abs(-dx * active.uy + dy * active.ux);
            const itemSpaceWidth = resolvePositiveSpaceWidth(item.spaceWidth);
            const gapSpaceWidth = pendingSpace ? (along > 0 ? along : resolvePositiveSpaceWidth(pendingSpace.width)) : null;
            const canMergeSpace =
                pendingSpace !== null
                    ? along >= active.fontHeight * INLINE_COALESCE_MIN_JOIN_GAP_RATIO &&
                      along <= active.fontHeight * INLINE_COALESCE_MAX_SPACE_WIDTH_RATIO
                    : along >= active.fontHeight * INLINE_COALESCE_MIN_JOIN_GAP_RATIO &&
                      along <= active.fontHeight * INLINE_COALESCE_MAX_JOIN_GAP_RATIO;

            let spaceConsistent = true;
            if (gapSpaceWidth !== null || itemSpaceWidth !== null) {
                const minW = Math.min(
                    active.minSpaceWidth,
                    gapSpaceWidth ?? Number.POSITIVE_INFINITY,
                    itemSpaceWidth ?? Number.POSITIVE_INFINITY,
                );
                const maxW = Math.max(
                    active.maxSpaceWidth,
                    gapSpaceWidth ?? Number.NEGATIVE_INFINITY,
                    itemSpaceWidth ?? Number.NEGATIVE_INFINITY,
                );
                if (maxW - minW > active.fontHeight * INLINE_COALESCE_MAX_SPACE_DIFF_RATIO) {
                    spaceConsistent = false;
                }
            }

            if (
                axisDot >= INLINE_COALESCE_MIN_AXIS_DOT &&
                heightDiff <= INLINE_COALESCE_MAX_HEIGHT_DIFF_RATIO &&
                horizScaleDiff <= INLINE_COALESCE_MAX_HORIZ_SCALE_DIFF_RATIO &&
                across <= active.fontHeight * INLINE_COALESCE_MAX_ACROSS_RATIO &&
                canMergeSpace &&
                spaceConsistent
            ) {
                if (pendingSpace) {
                    active.text += ' ';
                    if (gapSpaceWidth !== null) {
                        recordSpace(active, gapSpaceWidth);
                    }
                    active.mergedCount += 1;
                    pendingSpace = null;
                }
                if (itemSpaceWidth !== null) {
                    recordSpace(active, itemSpaceWidth);
                }
                active.text += item.str;
                active.endX = x + ux * width;
                active.endY = y + uy * width;
                active.hasEOL = item.hasEOL === true;
                active.mergedCount += 1;
                if (item.hasEOL) {
                    flush(true);
                }
                continue;
            }
        }

        flush();
        const initialSpace = resolvePositiveSpaceWidth(item.spaceWidth);
        active = {
            firstItem: item,
            fontName: item.fontName!,
            dir: item.dir,
            ux,
            uy,
            horizScale: scale,
            fontHeight,
            startX: x,
            startY: y,
            endX: x + ux * width,
            endY: y + uy * width,
            text: item.str,
            minSpaceWidth: initialSpace ?? Number.POSITIVE_INFINITY,
            maxSpaceWidth: initialSpace ?? Number.NEGATIVE_INFINITY,
            spaceWidthSum: initialSpace ?? 0,
            spaceWidthCount: initialSpace !== null ? 1 : 0,
            hasEOL: item.hasEOL === true,
            mergedCount: 1,
        };
        if (item.hasEOL) {
            flush(true);
        }
    }

    flush();
}

function isIdlessMarkedContentBegin(item: TPdfTextLayerContentItem): boolean {
    return (
        !isRawTextLayerItem(item) &&
        (item.type === 'beginMarkedContent' || item.type === 'beginMarkedContentProps') &&
        !(typeof item.id === 'string' && item.id.length > 0)
    );
}

/**
 * Coalesces both mirrored RTL glyph runs and contiguous same-font, same-line
 * word+space runs (when char metrics are present for exact `--word-spacing`
 * alignment), and elides balanced ID-less marked-content wrappers (which carry
 * no StructTree MCID) to cut per-page `position: absolute` span counts 3x–4x
 * without altering text content, column gutters, StructTree links, or character
 * alignment.
 */
export function coalescePdfTextLayerItems<TItem extends TPdfTextLayerContentItem>(
    items: readonly TItem[],
    styles?: Readonly<Record<string, IPdfTextRunStyle>>,
): TItem[] {
    const rtlCoalesced = coalesceMirroredRtlTextLayerItems(items, styles);
    // Classify a font's width table once, even on pages with thousands of
    // positioned words. OCR words can only be joined after font loading.
    const inlineFonts = new Set<string>();
    for (const [name, style] of Object.entries(styles ?? {})) {
        if (!style.vertical && style.charWidths && !isUniformGlyphlessOcrStyle(style)) {
            inlineFonts.add(name);
        }
    }
    if (!rtlCoalesced.some((item) => isCoalesceableInlineItem(item, inlineFonts) || isIdlessMarkedContentBegin(item))) {
        return rtlCoalesced;
    }

    const output: TPdfTextLayerContentItem[] = [];
    let rawSlice: IPdfTextLayerRawItem[] = [];
    const markedContentHasIdStack: boolean[] = [];
    const flushRawSlice = () => {
        if (rawSlice.length === 0) {
            return;
        }
        coalesceInlineTextLayerSlice(rawSlice, inlineFonts, output);
        rawSlice = [];
    };

    for (const item of rtlCoalesced) {
        if (isRawTextLayerItem(item)) {
            rawSlice.push(item);
            continue;
        }
        if (item.type === 'beginMarkedContent' || item.type === 'beginMarkedContentProps') {
            const hasId = typeof item.id === 'string' && item.id.length > 0;
            markedContentHasIdStack.push(hasId);
            if (hasId) {
                flushRawSlice();
                output.push(item);
            }
            continue;
        }
        if (item.type === 'endMarkedContent') {
            const hasId = markedContentHasIdStack.pop();
            if (hasId === false) {
                continue;
            }
            flushRawSlice();
            output.push(item);
            continue;
        }
        flushRawSlice();
        output.push(item);
    }
    flushRawSlice();
    return output.length === rtlCoalesced.length ? rtlCoalesced : (output as TItem[]);
}

const sameLayerTransform = (a?: readonly number[] | undefined, b?: readonly number[] | undefined) =>
    a?.length === 6 && b?.length === 6 && a.every((v, i) => Number.isFinite(v) && v === b[i]);

interface ICoincidentLayerItem {
    readonly str: string;
    readonly dir?: string | undefined;
    readonly width?: number | undefined;
    readonly height?: number | undefined;
    readonly transform?: readonly number[] | undefined;
    readonly hasEOL?: boolean | undefined;
}
interface ICoincidentEntry<T extends ICoincidentLayerItem> {
    item: T;
    rawIndex: number;
    lineAfter: boolean;
}

const sameCoincidentEntry = <T extends ICoincidentLayerItem>(a: ICoincidentEntry<T>, b: ICoincidentEntry<T>) =>
    a.lineAfter === b.lineAfter &&
    a.item.str === b.item.str &&
    (a.item.dir ?? 'ltr') === (b.item.dir ?? 'ltr') &&
    (a.item.width ?? 0) === (b.item.width ?? 0) &&
    (a.item.height ?? 0) === (b.item.height ?? 0) &&
    sameLayerTransform(a.item.transform, b.item.transform);

/** Matches native `keep_one_layer`: returns the raw index where a coincident duplicate starts, or `null`. */
export function findCoincidentLayerEndIndex<T extends ICoincidentLayerItem>(
    items: ReadonlyArray<T | IPdfTextLayerMarkedContentItem>,
    isAccepted?: (item: T) => boolean,
): number | null {
    let first: T | null = null;
    let firstTransform: readonly number[] | null = null;
    let firstIndex = -1;
    let hasRepeat = false;
    for (let i = 0; i < items.length; i += 1) {
        const item = items[i]!;
        if (!('str' in item)) {
            continue;
        }
        if (!first) {
            if (isAccepted && !isAccepted(item)) {
                continue;
            }
            if (!sameLayerTransform(item.transform, item.transform)) {
                return null;
            }
            first = item;
            firstTransform = item.transform!;
            firstIndex = i;
        } else if (
            item.transform !== undefined &&
            item.transform[4] === firstTransform![4] &&
            item.transform[5] === firstTransform![5] &&
            item.str === first.str &&
            (!isAccepted || isAccepted(item))
        ) {
            hasRepeat = true;
            break;
        }
    }
    if (!hasRepeat) {
        return null;
    }
    const accepted: Array<ICoincidentEntry<T>> = [];
    for (let i = firstIndex; i < items.length; i += 1) {
        const item = items[i]!;
        if (!('str' in item)) {
            continue;
        }
        if (isAccepted && !isAccepted(item)) {
            if (item.hasEOL && accepted.length > 0) {
                accepted[accepted.length - 1]!.lineAfter = true;
            }
            continue;
        }
        accepted.push({ item, rawIndex: i, lineAfter: item.hasEOL === true });
    }
    for (let copies = Math.min(16, accepted.length); copies >= 2; copies -= 1) {
        const n = accepted.length / copies;
        if (
            accepted.length % copies === 0 &&
            accepted.slice(0, accepted.length - n).every((a, i) => sameCoincidentEntry(a, accepted[i + n]!)) &&
            accepted.slice(0, n).reduce((s, e) => s + e.item.str.length + (e.lineAfter ? 1 : 0), 0) >= (copies === 2 ? 160 : 48)
        ) {
            return accepted[n]!.rawIndex;
        }
    }
    return null;
}

export function coalescePdfTextLayerContent<TContent extends IPdfTextLayerContentLike>(content: TContent): TContent {
    const coalesced = coalescePdfTextLayerItems(content.items, content.styles);
    if (coalesced === content.items) {
        return content;
    }
    return {
        ...content,
        items: coalesced,
    };
}
