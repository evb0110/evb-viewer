import type {IPdfjsPageViewBox} from '@pdf-core/pdfjsTextGeometry';

interface IPdfjsTextRunGeometry {
    str: string;
    transform: readonly number[];
    width: number;
    height: number;
}

interface IPdfjsTextRunStyle {
    vertical?: boolean;
    ascent?: number;
    descent?: number;
}

/**
 * PDF.js runs the bidi algorithm over each text chunk it builds and reverses a
 * right-to-left one. A writer that draws right-to-left text in logical order,
 * one positioned glyph per chunk (the EVB OCR layer does, so PDF.js cannot
 * reverse whole words), gets three changes back:
 *
 * - a combining mark comes before its letter: `ַה` for `הַ`;
 * - the space PDF.js put before a word's first letter comes after it: `ا ` for
 *   ` ا`;
 * - a combining mark that has an advance in its font leaves a gap PDF.js fills
 *   with a space item, which splits the word: `הַ`, ` `, `קְ`.
 *
 * Such a writer draws each glyph mirrored, advancing leftwards; a writer that
 * draws right-to-left text in visual order does not, and PDF.js's reversal is
 * right for it. The space repairs apply only to mirrored glyphs.
 *
 * Search text and the search highlight's map of the rendered text layer both
 * undo the changes here. A caller with glyph geometry proves that two glyphs
 * touch; the text layer has only each glyph's mirroring and treats
 * neighbouring glyphs as touching, as its contiguous text already does.
 */
export interface IPdfjsTextItem {
    text: string;
    /** The item's PDF.js direction: `ltr`, `rtl` or `ttb`. */
    dir: string;
    separatorAfter?: 'line' | 'none';
    transform?: readonly number[];
    width?: number;
    fontName?: string;
    /** Whether the glyph is drawn mirrored, for a caller without `transform`. */
    mirrored?: boolean;
}

/** Puts the combining marks PDF.js moved before a right-to-left letter back after it. */
export function restorePdfjsCombiningMarkOrder(text: string, direction: string) {
    if (direction !== 'rtl') {
        return text;
    }
    return text.replace(/^(\p{M}+)([^\p{M}])/u, '$2$1');
}

/** One drawn glyph: a single character and the marks drawn on it. */
function isPdfjsGlyphRun(text: string) {
    return /^\s*\S\p{M}*$/u.test(text);
}

function hasGlyphGeometry(item: IPdfjsTextItem) {
    return item.transform !== undefined && item.width !== undefined;
}

/** A logical-order right-to-left glyph: mirrored, so it advances leftwards. */
function isLogicalOrderRtlGlyph(item: IPdfjsTextItem) {
    const [a = 1, b = 0, c = 0, d = 1] = item.transform ?? [];
    return item.dir === 'rtl' && (item.transform ? a * d - b * c < 0 : item.mirrored === true);
}

/**
 * Whether `current` is drawn where `previous` ends, in the same font. Items
 * without geometry are taken to touch.
 */
function areAdjacentPdfjsGlyphs(previous: IPdfjsTextItem, previousText: string, current: IPdfjsTextItem) {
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
 * A space item PDF.js made from a combining mark's advance, inside a word of
 * mirrored (logical-order) glyphs. Only an ordinary space qualifies, so a line
 * break stays; geometry, when present, also bounds the space's width.
 */
function isPdfjsMarkAdvanceSpace(
    previous: IPdfjsTextItem | undefined,
    previousText: string | undefined,
    item: IPdfjsTextItem,
    nextText: string | undefined,
) {
    return (
        /^ +$/u.test(item.text) &&
        previous !== undefined &&
        isLogicalOrderRtlGlyph(previous) &&
        previousText !== undefined &&
        /\p{M}$/u.test(previousText) &&
        nextText !== undefined &&
        isPdfjsGlyphRun(nextText) &&
        !/^\s/u.test(nextText) &&
        (!hasGlyphGeometry(item) || !hasGlyphGeometry(previous) || item.width! <= Math.max(0.75, previous.width! * 1.25))
    );
}

/**
 * Each item's text in logical order: marks after their letter, a word's
 * leading space before it, and `''` for a space PDF.js made inside a word.
 * The result has one entry per item, so callers keep their own item offsets.
 */
export function restorePdfjsRtlItemTexts(items: readonly IPdfjsTextItem[]) {
    const texts = items.map((item) => restorePdfjsCombiningMarkOrder(item.text, item.dir));
    return texts.map((text, index) => {
        const item = items[index]!;
        const next = items[index + 1];
        const nextText = texts[index + 1];
        if (isPdfjsMarkAdvanceSpace(items[index - 1], texts[index - 1], item, nextText)) {
            return '';
        }
        const [, glyph, space] = (isLogicalOrderRtlGlyph(item) ? /^(\S\p{M}*)(\s+)$/u.exec(text) : null) ?? [];
        if (
            glyph !== undefined &&
            space !== undefined &&
            next !== undefined &&
            nextText !== undefined &&
            isPdfjsGlyphRun(nextText) &&
            !/^\s/u.test(nextText) &&
            areAdjacentPdfjsGlyphs(item, text, next)
        ) {
            return `${space}${glyph}`;
        }
        return text;
    });
}

export interface IPositionedPdfjsGlyphMerger<TItem extends IPdfjsTextItem = IPdfjsTextItem> {
    push(item: TItem, restoredText: string): void;
    finish(): void;
}

/**
 * Shared stateful merger for positioned single-glyph runs. Both the mapped
 * array helper (`mergePositionedPdfjsGlyphItems`) and bounded streaming visible
 * text accumulation feed restored items through this single owner so glyph
 * adjacency and mark-advance drop rules never diverge.
 */
export function createPositionedPdfjsGlyphMerger<TItem extends IPdfjsTextItem>(
    onEmit: (item: TItem) => void,
): IPositionedPdfjsGlyphMerger<TItem> {
    let pending: TItem | undefined;
    let pendingIsGlyphRun = false;

    return {
        push(item, restoredText) {
            if (restoredText === '' && item.text !== '') {
                return;
            }
            const isGlyphRun = isPdfjsGlyphRun(restoredText);
            if (
                pending !== undefined &&
                pendingIsGlyphRun &&
                isGlyphRun &&
                !/^\s/u.test(restoredText) &&
                hasGlyphGeometry(pending) &&
                hasGlyphGeometry(item) &&
                areAdjacentPdfjsGlyphs(pending, pending.text, item)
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
 * The items with PDF.js's right-to-left changes undone and each word's
 * positioned glyphs joined into one item, so a search assembler's item
 * separators fall only between words.
 */
export function mergePositionedPdfjsGlyphItems<TItem extends IPdfjsTextItem>(items: readonly TItem[]) {
    const texts = restorePdfjsRtlItemTexts(items);
    const merged: TItem[] = [];
    const merger = createPositionedPdfjsGlyphMerger<TItem>((item) => {
        merged.push(item);
    });
    for (let index = 0; index < items.length; index += 1) {
        merger.push(items[index]!, texts[index]!);
    }
    merger.finish();
    return merged;
}

export function pdfjsTextItemIntersectsBox(
    box: Pick<IPdfjsPageViewBox, 'xMin' | 'xMax' | 'yMin' | 'yMax'>,
    item: IPdfjsTextRunGeometry,
    style?: IPdfjsTextRunStyle,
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

export interface IPdfjsTextLayerRawItem {
    readonly str: string;
    readonly dir: string;
    readonly transform: readonly number[];
    readonly width: number;
    readonly height: number;
    readonly fontName?: string | undefined;
    readonly hasEOL: boolean;
    readonly actualText?: boolean | undefined;
}

export interface IPdfjsTextLayerMarkedContentItem {
    readonly type: string;
    readonly id?: string | undefined;
}

export type TPdfjsTextLayerContentItem = IPdfjsTextLayerRawItem | IPdfjsTextLayerMarkedContentItem;

export interface IPdfjsTextLayerContentLike<
    TItem extends TPdfjsTextLayerContentItem = TPdfjsTextLayerContentItem,
    TStyle extends IPdfjsTextRunStyle = IPdfjsTextRunStyle,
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

function isRawTextLayerItem(item: TPdfjsTextLayerContentItem): item is IPdfjsTextLayerRawItem {
    return 'str' in item && typeof item.str === 'string';
}

function isMirroredNonVerticalTextLayerItem(
    item: TPdfjsTextLayerContentItem,
    styles?: Readonly<Record<string, IPdfjsTextRunStyle>>,
): item is IPdfjsTextLayerRawItem {
    if (!isRawTextLayerItem(item)) {
        return false;
    }
    const {transform} = item;
    if (!Array.isArray(transform) || transform.length !== 6 || !transform.every(Number.isFinite)) {
        return false;
    }
    if (item.fontName && styles?.[item.fontName]?.vertical) {
        return false;
    }
    const [a, b, c, d] = transform as [number, number, number, number, number, number];
    return a * d - b * c < 0;
}

function toPdfjsTextItem(item: IPdfjsTextLayerRawItem): IPdfjsTextItem {
    return {
        text: item.str,
        dir: item.dir,
        separatorAfter: item.hasEOL ? 'line' : 'none',
        transform: item.transform,
        width: item.width,
        ...(item.fontName !== undefined ? {fontName: item.fontName} : {}),
    };
}

interface IMirroredRtlCoalesceRun<TItem extends IPdfjsTextLayerRawItem> {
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
}

function emitMirroredRtlRun<TItem extends IPdfjsTextLayerRawItem>(
    run: IMirroredRtlCoalesceRun<TItem>,
    output: TPdfjsTextLayerContentItem[],
) {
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
    output.push({
        ...first,
        str: run.text,
        dir: 'rtl',
        transform: [-firstA, -firstB, firstC, firstD, originX, originY],
        width: totalWidth,
        height: run.maxFontHeight,
        hasEOL: run.hasEOL,
    });
}

function coalesceMirroredRtlRawSlice<TItem extends IPdfjsTextLayerRawItem>(
    slice: readonly TItem[],
    styles: Readonly<Record<string, IPdfjsTextRunStyle>> | undefined,
    output: TPdfjsTextLayerContentItem[],
) {
    const adapterItems = slice.map(toPdfjsTextItem);
    const restoredTexts = restorePdfjsRtlItemTexts(adapterItems);
    let activeRun: IMirroredRtlCoalesceRun<TItem> | null = null;
    let hasPendingSpace = false;

    const flushRun = (forceEOL = false) => {
        if (!activeRun) {
            hasPendingSpace = false;
            return;
        }
        if (forceEOL) {
            activeRun.hasEOL = true;
        }
        emitMirroredRtlRun(activeRun, output);
        activeRun = null;
        hasPendingSpace = false;
    };

    const canContinueRunAt = (
        run: IMirroredRtlCoalesceRun<TItem>,
        candidate: TItem,
    ): {canJoin: boolean; alongDelta: number; acrossFromStart: number; ux: number; uy: number; fontHeight: number} | null => {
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
        return {canJoin, alongDelta, acrossFromStart, ux, uy, fontHeight};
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

        // Empty EOL marker emitted by PDF.js between mirrored lines (or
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
                hasPendingSpace = true;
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
            const {alongDelta, acrossFromStart} = continuation;
            const needsSpace =
                !activeRun.text.endsWith(' ') &&
                !restored.startsWith(' ') &&
                (hasPendingSpace ||
                    (!areAdjacentPdfjsGlyphs(toPdfjsTextItem(activeRun.lastItem), activeRun.lastRestoredText, adapterItems[index]!) &&
                        alongDelta > Math.max(1, activeRun.fontHeight * MIRRORED_RTL_IMPLICIT_SPACE_GAP_RATIO)));
            if (needsSpace) {
                activeRun.text += ' ';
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
            if (item.hasEOL) {
                flushRun(true);
            }
            continue;
        }

        flushRun();
        const initialText = restored.replace(/^ +/u, '');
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
        };
        if (item.hasEOL) {
            flushRun(true);
        }
    }

    flushRun();
}

/**
 * Coalesces mirrored single-glyph right-to-left runs (as emitted by EVB's OCR
 * PDF layer so PDF.js's bidi pass cannot scramble combining marks) into unified
 * positive-scale `dir="rtl"` line items before `TextLayer` renders them.
 *
 * Non-mirrored LTR and visual-order RTL text passes through unchanged.
 */
export function coalesceMirroredRtlTextLayerItems<TItem extends TPdfjsTextLayerContentItem>(
    items: readonly TItem[],
    styles?: Readonly<Record<string, IPdfjsTextRunStyle>>,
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

    const output: TPdfjsTextLayerContentItem[] = [];
    let rawSlice: IPdfjsTextLayerRawItem[] = [];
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

export function coalesceMirroredRtlTextContent<TContent extends IPdfjsTextLayerContentLike>(content: TContent): TContent {
    const coalesced = coalesceMirroredRtlTextLayerItems(content.items, content.styles);
    if (coalesced === content.items) {
        return content;
    }
    return {
        ...content,
        items: coalesced,
    };
}

/**
 * Streaming transform for `page.streamTextContent()` that buffers only an open
 * mirrored RTL tail across chunk boundaries, keeping non-mirrored chunks
 * zero-copy.
 */
export function createMirroredRtlTextContentTransformStream<TContent extends IPdfjsTextLayerContentLike>() {
    let pendingItems: TPdfjsTextLayerContentItem[] = [];
    let mergedStyles: Record<string, IPdfjsTextRunStyle> = {};
    let mergedLang: string | null = null;
    let lastChunk: TContent | null = null;

    return new TransformStream<TContent, TContent>({
        transform(chunk, controller) {
            if (pendingItems.length === 0) {
                let hasMirrored = false;
                for (const item of chunk.items) {
                    if (isMirroredNonVerticalTextLayerItem(item, chunk.styles)) {
                        hasMirrored = true;
                        break;
                    }
                }
                if (!hasMirrored) {
                    controller.enqueue(chunk);
                    return;
                }
            }

            lastChunk = chunk;
            mergedStyles = {...mergedStyles, ...chunk.styles};
            mergedLang = chunk.lang ?? mergedLang;
            const combined = pendingItems.length > 0 ? [...pendingItems, ...chunk.items] : [...chunk.items];

            // Find the last hard boundary (marked content, non-mirrored item,
            // or non-empty explicit EOL) so a mirrored RTL line split across
            // stream chunks stays together until its next boundary or flush.
            let flushEnd = 0;
            for (let index = combined.length - 1; index >= 0; index -= 1) {
                const item = combined[index]!;
                if (!isMirroredNonVerticalTextLayerItem(item, mergedStyles) || (item.hasEOL && item.str !== '')) {
                    flushEnd = index + 1;
                    break;
                }
            }

            if (flushEnd > 0) {
                const ready = combined.slice(0, flushEnd);
                pendingItems = combined.slice(flushEnd);
                controller.enqueue({
                    ...chunk,
                    items: coalesceMirroredRtlTextLayerItems(ready, mergedStyles),
                    styles: mergedStyles,
                    lang: mergedLang,
                });
            } else {
                pendingItems = combined;
            }
        },
        flush(controller) {
            if (pendingItems.length === 0 || !lastChunk) {
                return;
            }
            const remaining = pendingItems;
            pendingItems = [];
            controller.enqueue({
                ...lastChunk,
                items: coalesceMirroredRtlTextLayerItems(remaining, mergedStyles),
                styles: mergedStyles,
                lang: mergedLang,
            });
        },
    });
}
