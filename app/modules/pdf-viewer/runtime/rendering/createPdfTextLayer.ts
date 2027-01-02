import { ensurePdfPageIdentityScope, formatPdfMarkedContentDomId } from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import type { IPdfMarkedContent, IPdfTextContent, IPdfTextItem, IPdfTextStyle, IPdfViewport } from '@app/types/pdfDocument';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import { buildOcrTextLayerBands, joinOcrWords, OCR_BAND_ASCENT } from '@app/modules/pdf-viewer/runtime/rendering/ocrTextLayerBands';
import { findCoincidentLayerEndIndex, isUniformGlyphlessOcrStyle } from '@pdf-core/pdfTextItems';
import {
    ensurePdfMetricsFont,
    measureMetricsFontTextWidth,
    resolveMetricsFontBaselineRatio,
    type ILoadedPdfMetricsFont,
} from '@app/modules/pdf-viewer/runtime/rendering/pdfMetricsFont';

export interface ICreatePdfTextLayerOptions {
    textContentSource: IPdfTextContent;
    container: HTMLElement;
    viewport: IPdfViewport;
    identityScope?: string | undefined;
    /** Cooperative task yield invoked between bounded item batches; defaults to macrotask `yieldToBrowser`. */
    yieldControl?: (() => Promise<void> | void) | undefined;
}

export interface IPdfTextLayerUpdateOptions {
    viewport: IPdfViewport;
    onBefore?: () => void;
}

export interface IPdfTextLayer {
    render(): Promise<void>;
    update(options: IPdfTextLayerUpdateOptions): void;
    cancel(): void;
    readonly textDivs: HTMLElement[];
    readonly textContentItemsStr: string[];
    readonly textContent: Pick<IPdfTextContent, 'items' | 'styles'>;
}

type TMatrix = readonly [number, number, number, number, number, number];
type TQuarterRotation = 0 | 90 | 180 | 270;

interface IPageBounds {
    readonly pageX: number;
    readonly pageY: number;
    readonly pageWidth: number;
    readonly pageHeight: number;
}

const DEFAULT_FONT_ASCENT = 0.8;
const DEFAULT_FONT_FAMILY = 'sans-serif';
const MEASURE_FONT_SIZE_PX = 30;
const SCALE_EPSILON = 1e-4;
const WORD_SPACING_EPSILON_PX = 1e-4;
const MAX_STANDALONE_SPACE_WIDTH_RATIO = 1.5;
const ANGLE_EPSILON_DEG = 0.25;
const MAX_ASPECT_SCALE_X = 100;
const TEXT_ZOOM_PROBE_PX = 200;
const TEXT_ZOOM_EPSILON = 1e-3;
const MIN_VALID_TEXT_ZOOM = 0.25;
const MAX_VALID_TEXT_ZOOM = 5;
const MIN_FONT_FLOOR_EPSILON = 1e-2;
const ANDROID_TEXT_ZOOM_CHANGE_EVENT_NAME = 'evb:text-zoom-change';

interface IBrowserFontMetrics {
    readonly minFontSizePx: number;
    readonly textZoom: number;
}

const DEFAULT_BROWSER_FONT_METRICS: IBrowserFontMetrics = {
    minFontSizePx: 0,
    textZoom: 1,
};
const TEXT_LAYER_ITEM_BATCH_SIZE = 128;

function createCancellationError(): DOMException {
    return new DOMException('Text layer rendering was cancelled', 'AbortError');
}

function isFiniteNumber(value: unknown): value is number {
    return typeof value === 'number' && Number.isFinite(value);
}

function normalizeQuarterRotation(rotation: number | undefined): TQuarterRotation {
    if (!isFiniteNumber(rotation)) {
        return 0;
    }
    const normalized = ((Math.round(rotation) % 360) + 360) % 360;
    if (normalized === 90 || normalized === 180 || normalized === 270) {
        return normalized;
    }
    return 0;
}

function resolveTotalScale(viewport: IPdfViewport): {
    scaleFactor: number;
    userUnit: number;
    totalScaleFactor: number;
} {
    const scaleFactor = isFiniteNumber(viewport.scale) && viewport.scale > 0 ? viewport.scale : 1;
    const userUnit = isFiniteNumber(viewport.userUnit) && viewport.userUnit > 0 ? viewport.userUnit : 1;
    return {
        scaleFactor,
        userUnit,
        totalScaleFactor: scaleFactor * userUnit,
    };
}

function resolvePageBounds(viewport: IPdfViewport): IPageBounds {
    if (Array.isArray(viewport.viewBox) && viewport.viewBox.length >= 4) {
        const [x0, y0, x1, y1] = viewport.viewBox;
        if (isFiniteNumber(x0) && isFiniteNumber(y0) && isFiniteNumber(x1) && isFiniteNumber(y1)) {
            const pageWidth = Math.abs(x1 - x0);
            const pageHeight = Math.abs(y1 - y0);
            if (pageWidth > 0 && pageHeight > 0) {
                return {
                    pageX: Math.min(x0, x1),
                    pageY: Math.min(y0, y1),
                    pageWidth,
                    pageHeight,
                };
            }
        }
    }

    const rawDims = viewport.rawDims;
    if (
        rawDims &&
        isFiniteNumber(rawDims.pageWidth) &&
        rawDims.pageWidth > 0 &&
        isFiniteNumber(rawDims.pageHeight) &&
        rawDims.pageHeight > 0
    ) {
        return {
            pageX: isFiniteNumber(rawDims.pageX) ? rawDims.pageX : 0,
            pageY: isFiniteNumber(rawDims.pageY) ? rawDims.pageY : 0,
            pageWidth: rawDims.pageWidth,
            pageHeight: rawDims.pageHeight,
        };
    }

    const { totalScaleFactor } = resolveTotalScale(viewport);
    const rotation = normalizeQuarterRotation(viewport.rotation);
    const swapped = rotation === 90 || rotation === 270;
    const rawW = isFiniteNumber(viewport.width) && viewport.width > 0 ? viewport.width / totalScaleFactor : 1;
    const rawH = isFiniteNumber(viewport.height) && viewport.height > 0 ? viewport.height / totalScaleFactor : 1;
    return {
        pageX: 0,
        pageY: 0,
        pageWidth: swapped ? rawH : rawW,
        pageHeight: swapped ? rawW : rawH,
    };
}

function buildUnrotatedPageMatrix(bounds: IPageBounds, dontFlip: boolean | undefined): TMatrix {
    if (dontFlip === true) {
        return [1, 0, 0, 1, -bounds.pageX, -bounds.pageY];
    }
    return [1, 0, 0, -1, -bounds.pageX, bounds.pageY + bounds.pageHeight];
}

function multiplyMatrices(left: TMatrix, right: TMatrix): TMatrix {
    const [a1, b1, c1, d1, e1, f1] = left;
    const [a2, b2, c2, d2, e2, f2] = right;
    return [a1 * a2 + c1 * b2, b1 * a2 + d1 * b2, a1 * c2 + c1 * d2, b1 * c2 + d1 * d2, a1 * e2 + c1 * f2 + e1, b1 * e2 + d1 * f2 + f1];
}

function isTextItem(item: IPdfTextItem | IPdfMarkedContent): item is IPdfTextItem {
    return typeof item === 'object' && item !== null && 'str' in item && typeof item.str === 'string';
}

function isMarkedContentItem(item: IPdfTextItem | IPdfMarkedContent): item is IPdfMarkedContent {
    return typeof item === 'object' && item !== null && !('str' in item) && 'type' in item && typeof item.type === 'string';
}

function createMeasureContext(doc: Document): CanvasRenderingContext2D | null {
    try {
        const canvas = doc.createElement('canvas');
        canvas.width = 1;
        canvas.height = 1;
        return canvas.getContext('2d');
    } catch {
        return null;
    }
}

function measureCanvasTextWidth(
    ctx: CanvasRenderingContext2D | null,
    text: string,
    fontHeight: number,
    fontFamily: string,
    lastFontRef: { value: string },
): number | null {
    if (!ctx || text.length === 0 || fontHeight <= 0) {
        return null;
    }
    const fontSpec = `${MEASURE_FONT_SIZE_PX}px ${fontFamily}`;
    if (lastFontRef.value !== fontSpec) {
        ctx.font = fontSpec;
        lastFontRef.value = fontSpec;
    }
    const width = ctx.measureText(text).width;
    if (!isFiniteNumber(width) || width <= 0) {
        return null;
    }
    return width * (fontHeight / MEASURE_FONT_SIZE_PX);
}

function resolveFontAscentRatio(
    fontAscentCache: Map<string, number>,
    style: IPdfTextStyle | undefined,
    ctx: CanvasRenderingContext2D | null,
    lastFontRef: { value: string },
): number {
    const fontFamily = style?.fontFamily || DEFAULT_FONT_FAMILY;

    if (ctx) {
        const cached = fontAscentCache.get(fontFamily);
        if (cached !== undefined) {
            return cached;
        }
        const fontSpec = `${MEASURE_FONT_SIZE_PX}px ${fontFamily}`;
        if (lastFontRef.value !== fontSpec) {
            ctx.font = fontSpec;
            lastFontRef.value = fontSpec;
        }
        const metrics = ctx.measureText('M');
        const ascent = metrics.fontBoundingBoxAscent;
        const descent = metrics.fontBoundingBoxDescent;
        if (isFiniteNumber(ascent) && isFiniteNumber(descent) && ascent + descent > 0) {
            const ratio = ascent / (ascent + descent);
            if (ratio > 0 && ratio <= 1.5) {
                fontAscentCache.set(fontFamily, ratio);
                return ratio;
            }
        }
    }

    if (style) {
        if (isFiniteNumber(style.ascent) && style.ascent > 0) {
            return style.ascent;
        }
        if (isFiniteNumber(style.descent)) {
            const derived = 1 + style.descent;
            if (derived > 0 && derived <= 1.5) {
                return derived;
            }
        }
    }

    return DEFAULT_FONT_ASCENT;
}

function formatCssNumber(value: number, decimals: number): string {
    const normalized = Math.abs(value) < 1e-10 ? 0 : value;
    const fixed = normalized.toFixed(decimals);
    return fixed.replace(/\.?0+$/u, '') || '0';
}

const cachedBrowserFontMetricsByDoc = new WeakMap<Document, { getComputedStyle: Window['getComputedStyle']; value: IBrowserFontMetrics }>();
const textZoomListenersByDoc = new WeakMap<Document, { view: Window; callbacks: Set<() => void>; onTextZoomChange: () => void }>();

function invalidateBrowserFontMetricsCache(doc: Document): void {
    cachedBrowserFontMetricsByDoc.delete(doc);
}

function registerTextZoomListener(doc: Document, callback: () => void): () => void {
    const view = doc.defaultView;
    if (!view || typeof view.addEventListener !== 'function' || typeof view.removeEventListener !== 'function') {
        return () => {};
    }
    let entry = textZoomListenersByDoc.get(doc);
    if (!entry) {
        const callbacks = new Set<() => void>();
        const onTextZoomChange = () => {
            invalidateBrowserFontMetricsCache(doc);
            for (const notify of Array.from(callbacks)) {
                notify();
            }
        };
        entry = { view, callbacks, onTextZoomChange };
        textZoomListenersByDoc.set(doc, entry);
        view.addEventListener(ANDROID_TEXT_ZOOM_CHANGE_EVENT_NAME, onTextZoomChange);
    }
    entry.callbacks.add(callback);
    return () => {
        const current = textZoomListenersByDoc.get(doc);
        if (!current) {
            return;
        }
        current.callbacks.delete(callback);
        if (current.callbacks.size === 0) {
            current.view.removeEventListener(ANDROID_TEXT_ZOOM_CHANGE_EVENT_NAME, current.onTextZoomChange);
            textZoomListenersByDoc.delete(doc);
        }
    };
}

function hasInheritedTotalScale(container: HTMLElement): boolean {
    let ancestor = container.parentElement;
    if (!ancestor) {
        return false;
    }
    // Check inline CSS variables on immediate page/viewer ancestors first to
    // avoid triggering synchronous style recalculation via getComputedStyle.
    for (let depth = 0; ancestor && depth < 4; depth += 1) {
        if (ancestor.style.getPropertyValue('--total-scale-factor').trim().length > 0) {
            return true;
        }
        ancestor = ancestor.parentElement;
    }
    const parent = container.parentElement;
    const view = container.ownerDocument?.defaultView;
    if (!parent || !view || typeof view.getComputedStyle !== 'function') {
        return false;
    }
    const raw = view.getComputedStyle(parent).getPropertyValue('--total-scale-factor').trim();
    return raw.length > 0;
}

function detectBrowserFontMetrics(container: HTMLElement): IBrowserFontMetrics {
    const doc = container.ownerDocument;
    if (!doc) {
        return DEFAULT_BROWSER_FONT_METRICS;
    }
    const view = doc.defaultView;
    if (!view || typeof view.getComputedStyle !== 'function') {
        return DEFAULT_BROWSER_FONT_METRICS;
    }
    const cached = cachedBrowserFontMetricsByDoc.get(doc);
    if (cached && cached.getComputedStyle === view.getComputedStyle) {
        return cached.value;
    }
    // Probe on the live document body so off-DOM staged text layers (rendered
    // into a detached cloned page host before replacing the mounted layer)
    // still receive exact `--text-zoom` and `--min-font-size` compensation.
    const probeHost = doc.body?.isConnected ? doc.body : container.isConnected ? container : null;
    if (!probeHost) {
        return DEFAULT_BROWSER_FONT_METRICS;
    }
    const minProbe = doc.createElement('span');
    minProbe.style.cssText = 'position:fixed;top:-9999px;left:-9999px;visibility:hidden;pointer-events:none;font-size:1px;';
    minProbe.textContent = 'x';
    const zoomProbe = doc.createElement('span');
    zoomProbe.style.cssText = `position:fixed;top:-9999px;left:-9999px;visibility:hidden;pointer-events:none;font-size:${String(TEXT_ZOOM_PROBE_PX)}px;`;
    zoomProbe.textContent = 'x';
    probeHost.append(minProbe, zoomProbe);
    const computedMin = Number.parseFloat(view.getComputedStyle(minProbe).fontSize);
    const computedZoom = Number.parseFloat(view.getComputedStyle(zoomProbe).fontSize);
    minProbe.remove();
    zoomProbe.remove();

    let textZoom = 1;
    if (
        isFiniteNumber(computedZoom) &&
        computedZoom > 0 &&
        (!isFiniteNumber(computedMin) || computedZoom > computedMin + MIN_FONT_FLOOR_EPSILON)
    ) {
        const candidateZoom = computedZoom / TEXT_ZOOM_PROBE_PX;
        if (
            candidateZoom >= MIN_VALID_TEXT_ZOOM &&
            candidateZoom <= MAX_VALID_TEXT_ZOOM &&
            Math.abs(candidateZoom - 1) > TEXT_ZOOM_EPSILON
        ) {
            textZoom = candidateZoom;
        }
    }

    // Android WebView applies its minimum font size floor (e.g. 8px) before
    // multiplying by WebSettings.textZoom, so `computedMin` already includes
    // `textZoom`. Divide by `textZoom` only to confirm a floor above 1px, and
    // keep the post-zoom `computedMin` as the threshold because `--text-zoom`
    // pre-divides span font sizes before Blink applies the floor.
    const unzoomedMin = isFiniteNumber(computedMin) ? computedMin / textZoom : 0;
    const minFontSizePx = isFiniteNumber(computedMin) && unzoomedMin > 1 + MIN_FONT_FLOOR_EPSILON ? computedMin : 0;

    const resolved: IBrowserFontMetrics = { minFontSizePx, textZoom };
    cachedBrowserFontMetricsByDoc.set(doc, { getComputedStyle: view.getComputedStyle, value: resolved });
    return resolved;
}

function parsePositivePx(raw: string | null | undefined): number | null {
    if (!raw) {
        return null;
    }
    const parsed = Number.parseFloat(raw);
    return isFiniteNumber(parsed) && parsed > 0 ? parsed : null;
}

export function syncPdfTextLayerTransform(textLayer: HTMLElement, displayWidth: number, displayHeight: number): boolean {
    if (textLayer.dataset.textLayerTransformScale !== 'true') {
        return false;
    }
    const baseWidth = Number.parseFloat(textLayer.dataset.textLayerBaseWidth ?? '');
    const baseHeight = Number.parseFloat(textLayer.dataset.textLayerBaseHeight ?? '');
    if (
        !isFiniteNumber(baseWidth) ||
        !isFiniteNumber(baseHeight) ||
        baseWidth <= 0 ||
        baseHeight <= 0 ||
        !isFiniteNumber(displayWidth) ||
        !isFiniteNumber(displayHeight) ||
        displayWidth <= 0 ||
        displayHeight <= 0
    ) {
        return false;
    }
    const rotation = normalizeQuarterRotation(Number(textLayer.getAttribute('data-main-rotation') ?? 0));
    let transform: string;
    if (rotation === 90) {
        transform = `scale(${String(displayWidth / baseHeight)}, ${String(displayHeight / baseWidth)}) rotate(90deg) translateY(-100%)`;
    } else if (rotation === 180) {
        transform = `scale(${String(displayWidth / baseWidth)}, ${String(displayHeight / baseHeight)}) rotate(180deg) translate(-100%, -100%)`;
    } else if (rotation === 270) {
        transform = `scale(${String(displayWidth / baseHeight)}, ${String(displayHeight / baseWidth)}) rotate(270deg) translateX(-100%)`;
    } else {
        transform = `scale(${String(displayWidth / baseWidth)}, ${String(displayHeight / baseHeight)})`;
    }
    if (textLayer.style.transform !== transform) {
        textLayer.style.transform = transform;
    }
    return true;
}

export function syncPdfTextLayerTransformFromPageContainer(pageContainer: HTMLElement, textLayer?: HTMLElement | null): boolean {
    const target = textLayer ?? pageContainer.querySelector<HTMLElement>('.text-layer');
    if (!target || target.dataset.textLayerTransformScale !== 'true') {
        return false;
    }
    const width = parsePositivePx(pageContainer.style.width);
    const height = parsePositivePx(pageContainer.style.height);
    if (width === null || height === null) {
        return false;
    }
    return syncPdfTextLayerTransform(target, width, height);
}

export function clearPdfTextLayerTransformScale(textLayer: HTMLElement): void {
    delete textLayer.dataset.textLayerTransformScale;
    delete textLayer.dataset.textLayerBaseWidth;
    delete textLayer.dataset.textLayerBaseHeight;
    textLayer.style.width = '';
    textLayer.style.height = '';
    textLayer.style.transform = '';
}

function extractValidTransform(transform: readonly number[] | undefined): TMatrix | null {
    if (!transform || transform.length < 6) {
        return null;
    }
    const a = transform[0];
    const b = transform[1];
    const c = transform[2];
    const d = transform[3];
    const e = transform[4];
    const f = transform[5];
    if (!isFiniteNumber(a) || !isFiniteNumber(b) || !isFiniteNumber(c) || !isFiniteNumber(d) || !isFiniteNumber(e) || !isFiniteNumber(f)) {
        return null;
    }
    return [a, b, c, d, e, f];
}

const PROPORTIONAL_OCR_CHAR_WIDTHS = {
    ' ': 250,
    '!': 333,
    '"': 408,
    "'": 180,
    '‘': 222,
    '’': 222,
    '“': 444,
    '”': 444,
    '(': 333,
    ')': 333,
    '[': 333,
    ']': 333,
    ',': 250,
    '-': 333,
    '.': 250,
    '/': 278,
    ':': 278,
    ';': 278,
    '\\': 278,
    '|': 200,
    '1': 444,
    i: 278,
    j: 278,
    l: 278,
    t: 278,
    f: 333,
    r: 333,
    s: 389,
    a: 444,
    c: 444,
    e: 444,
    z: 444,
    m: 778,
    w: 722,
    I: 333,
    J: 389,
    F: 556,
    P: 556,
    S: 556,
    E: 611,
    L: 611,
    T: 611,
    Z: 611,
    B: 667,
    C: 667,
    R: 667,
    A: 722,
    D: 722,
    G: 722,
    H: 722,
    K: 722,
    N: 722,
    O: 722,
    Q: 722,
    U: 722,
    V: 722,
    X: 722,
    Y: 722,
    M: 889,
    W: 944,
    ι: 278,
    ς: 389,
    τ: 400,
    μ: 556,
    ω: 680,
    ψ: 680,
    Ω: 744,
    Ψ: 744,
    і: 278,
    ї: 278,
    ј: 278,
    г: 389,
    м: 667,
    ж: 680,
    ю: 680,
    ф: 700,
    ш: 722,
    щ: 744,
    Ф: 760,
    Ж: 820,
    М: 833,
    Ю: 833,
    Ш: 889,
    Щ: 900,
} as const satisfies Readonly<Record<string, number>>;

const PROPORTIONAL_OCR_CHAR_WIDTH_MAP: ReadonlyMap<string, number> = new Map(Object.entries(PROPORTIONAL_OCR_CHAR_WIDTHS));

function lookupProportionalOcrWidth(ch: string, fallback: number): number {
    const direct = PROPORTIONAL_OCR_CHAR_WIDTH_MAP.get(ch);
    if (direct !== undefined) {
        return direct;
    }
    const base = ch.normalize('NFD')[0];
    if (base && base !== ch) {
        const baseWidth = PROPORTIONAL_OCR_CHAR_WIDTH_MAP.get(base);
        if (baseWidth !== undefined) {
            return baseWidth;
        }
    }
    return fallback;
}

/**
 * Tesseract / EVB invisible GlyphlessFont declares a uniform 500-unit advance
 * for every glyph. Fit proportional advances to the PDF boxes to align
 * sub-word search highlights and selections (e.g. `'Syrische`, `syrischer`).
 */
function buildProportionalOcrCharWidths(charWidths: Readonly<Record<string, number>>): Record<string, number> {
    const adjusted: Record<string, number> = Object.create(null) as Record<string, number>;
    for (const [key, rawAdvance] of Object.entries(charWidths)) {
        adjusted[key] = rawAdvance > 0 ? lookupProportionalOcrWidth(key, rawAdvance) : rawAdvance;
    }
    return adjusted;
}

/**
 * Independent DOM text layer for selectable and searchable PDF text.
 *
 * Positions spans in unrotated percentage coordinates with CSS custom properties
 * (`--font-height`, `--scale-x`, `--rotate`, `data-main-rotation`) so zoom and
 * rotation updates mutate the container in place without disturbing active
 * selections or search highlight ranges.
 */
export function createPdfTextLayer(options: ICreatePdfTextLayerOptions): IPdfTextLayer {
    const { textContentSource, container } = options;
    const yieldControl = options.yieldControl ?? yieldToBrowser;
    const textDivs: HTMLElement[] = [];
    const textContentItemsStr: string[] = [];
    const renderedTextItems: IPdfTextItem[] = [];
    let renderedTextStyles: Record<string, IPdfTextStyle> = {};
    const textContent: Pick<IPdfTextContent, 'items' | 'styles'> = {
        items: renderedTextItems,
        get styles() {
            return renderedTextStyles;
        },
    };

    let currentViewport = options.viewport;
    let cancelled = false;
    const cancelController = new AbortController();
    let ownsScaleCssVars = false;
    let minFontHeight = Number.POSITIVE_INFINITY;
    let minLayoutScale = 1;
    let unregisterTextZoomListener: (() => void) | null = null;
    const acquiredMetricsFonts: ILoadedPdfMetricsFont[] = [];

    function releaseAcquiredMetricsFonts(): void {
        while (acquiredMetricsFonts.length > 0) {
            const font = acquiredMetricsFonts.pop();
            font?.release();
        }
    }

    function detachTextZoomListener(): void {
        const unregister = unregisterTextZoomListener;
        unregisterTextZoomListener = null;
        unregister?.();
    }

    function ensureTextZoomListener(): void {
        if (unregisterTextZoomListener || cancelled) {
            return;
        }
        const doc = container.ownerDocument;
        if (!doc) {
            return;
        }
        let hasBeenConnected = container.isConnected;
        unregisterTextZoomListener = registerTextZoomListener(doc, () => {
            if (cancelled) {
                detachTextZoomListener();
                return;
            }
            if (container.isConnected) {
                hasBeenConnected = true;
            } else if (hasBeenConnected) {
                detachTextZoomListener();
                return;
            }
            syncFontMetricsVars(currentViewport);
        });
    }

    function syncContainerViewport(viewport: IPdfViewport, detectOwnership: boolean) {
        const rotation = normalizeQuarterRotation(viewport.rotation);
        container.setAttribute('data-main-rotation', String(rotation));

        if (detectOwnership) {
            ownsScaleCssVars = !hasInheritedTotalScale(container);
        }

        if (ownsScaleCssVars) {
            clearPdfTextLayerTransformScale(container);
            const { scaleFactor, userUnit, totalScaleFactor } = resolveTotalScale(viewport);
            container.style.setProperty('--scale-factor', String(scaleFactor));
            container.style.setProperty('--user-unit', String(userUnit));
            container.style.setProperty('--total-scale-factor', String(totalScaleFactor));
        } else {
            const bounds = resolvePageBounds(viewport);
            if (isFiniteNumber(bounds.pageWidth) && isFiniteNumber(bounds.pageHeight) && bounds.pageWidth > 0 && bounds.pageHeight > 0) {
                container.dataset.textLayerTransformScale = 'true';
                container.dataset.textLayerBaseWidth = String(bounds.pageWidth);
                container.dataset.textLayerBaseHeight = String(bounds.pageHeight);
                container.style.width = `${String(bounds.pageWidth)}px`;
                container.style.height = `${String(bounds.pageHeight)}px`;
                const parent = container.closest<HTMLElement>('.page_container') ?? container.parentElement;
                const displayWidth = parsePositivePx(parent?.style.width) ?? viewport.width;
                const displayHeight = parsePositivePx(parent?.style.height) ?? viewport.height;
                syncPdfTextLayerTransform(container, displayWidth, displayHeight);
            }
        }

        syncFontMetricsVars(viewport);
    }

    function syncFontMetricsVars(viewport: IPdfViewport) {
        const { minFontSizePx, textZoom } = detectBrowserFontMetrics(container);
        if (Math.abs(textZoom - 1) > TEXT_ZOOM_EPSILON) {
            container.style.setProperty('--text-zoom', formatCssNumber(textZoom, 4));
        } else {
            container.style.removeProperty('--text-zoom');
        }

        const effectiveScale = container.dataset.textLayerTransformScale === 'true' ? 1 : resolveTotalScale(viewport).totalScaleFactor;
        const smallestRenderedPx = minFontHeight * effectiveScale;
        const browserScale = minFontSizePx > 1 && smallestRenderedPx > 0 ? Math.ceil((minFontSizePx / smallestRenderedPx) * 100) / 100 : 1;
        const factor = Math.max(minLayoutScale, browserScale);
        if (factor > 1) {
            container.style.setProperty('--min-font-size', String(factor));
            container.dataset.hasMinFontSize = '1';
        } else {
            container.style.removeProperty('--min-font-size');
            delete container.dataset.hasMinFontSize;
        }
    }

    function render(): Promise<void> {
        if (cancelled) {
            return Promise.reject(createCancellationError());
        }

        const doc = container.ownerDocument;
        const bounds = resolvePageBounds(currentViewport);
        const pageMatrix = buildUnrotatedPageMatrix(bounds, currentViewport.dontFlip);
        const ctx = createMeasureContext(doc);
        const fontNames = Object.keys(textContentSource.styles);
        const ocrFonts = new Set(fontNames.filter((key) => isUniformGlyphlessOcrStyle(textContentSource.styles[key])));
        const ocrBands = buildOcrTextLayerBands(textContentSource.items, ocrFonts);
        // Browsers snap inline box edges to whole layout pixels even with
        // geometricPrecision. Use the text layer's inverse scale to keep that
        // rounding below 1/8 pt on small OCR lines without enlarging the page.
        minLayoutScale = ocrBands.size > 0 && ocrFonts.size === fontNames.length ? 8 : 1;
        const fontAscentCache = new Map<string, number>();
        const lastFontRef = { value: '' };
        const stylesByName: Record<string, IPdfTextStyle> = Object.create(null) as Record<string, IPdfTextStyle>;
        const metricsFontsByName = new Map<string, ILoadedPdfMetricsFont | null>();
        const markedContentStack: HTMLSpanElement[] = [];
        const pageIdentityScope = ensurePdfPageIdentityScope(container, options.identityScope);
        const assignedMarkedContentDomIds = new Set<string>();

        releaseAcquiredMetricsFonts();
        ensureTextZoomListener();
        textDivs.length = 0;
        textContentItemsStr.length = 0;
        renderedTextItems.length = 0;
        renderedTextStyles = {};
        minFontHeight = Number.POSITIVE_INFINITY;
        container.replaceChildren();
        syncContainerViewport(currentViewport, true);

        const sessionFragment = doc.createDocumentFragment();

        function currentParent(): Node {
            return markedContentStack.length > 0 ? markedContentStack[markedContentStack.length - 1]! : sessionFragment;
        }

        async function prepareMetricsFonts(styles: IPdfTextContent['styles'] | undefined): Promise<void> {
            if (!styles) {
                return;
            }
            const pending: Array<Promise<void>> = [];
            for (const [key, style] of Object.entries(styles)) {
                if (style.vertical === true || !style.charWidths || metricsFontsByName.has(key)) {
                    continue;
                }
                const ascent = isFiniteNumber(style.ascent) ? style.ascent : DEFAULT_FONT_ASCENT;
                const descent = isFiniteNumber(style.descent) ? style.descent : -0.2;
                const charWidths = ocrFonts.has(key) ? buildProportionalOcrCharWidths(style.charWidths) : style.charWidths;
                pending.push(
                    ensurePdfMetricsFont(doc, { ascent, descent, charWidths }).then(
                        (loaded) => {
                            if (loaded) {
                                if (cancelled) {
                                    loaded.release();
                                    return;
                                }
                                acquiredMetricsFonts.push(loaded);
                            }
                            metricsFontsByName.set(key, loaded);
                        },
                        (error) => {
                            if (!cancelled) {
                                throw error;
                            }
                        },
                    ),
                );
            }
            if (pending.length > 0) {
                await awaitWithAbort(Promise.all(pending), cancelController.signal);
            }
        }

        function appendItemRange(items: IPdfTextContent['items'], start: number, end: number) {
            for (let index = start; index < end; index += 1) {
                if (cancelled) {
                    return;
                }
                let rawItem = items[index]!;

                if (isMarkedContentItem(rawItem)) {
                    if (rawItem.type === 'beginMarkedContent' || rawItem.type === 'beginMarkedContentProps') {
                        const mcSpan = doc.createElement('span');
                        mcSpan.className = 'markedContent';
                        if (typeof rawItem.id === 'string' && rawItem.id.trim().length > 0) {
                            const domId = formatPdfMarkedContentDomId(pageIdentityScope, rawItem.id.trim());
                            if (!assignedMarkedContentDomIds.has(domId)) {
                                assignedMarkedContentDomIds.add(domId);
                                mcSpan.id = domId;
                            }
                        }
                        currentParent().appendChild(mcSpan);
                        markedContentStack.push(mcSpan);
                    } else if (rawItem.type === 'endMarkedContent') {
                        if (markedContentStack.length > 0) {
                            markedContentStack.pop();
                        }
                    }
                    continue;
                }

                if (!isTextItem(rawItem)) {
                    continue;
                }

                const bandHeight = ocrBands.get(rawItem);
                const ocrFont = bandHeight !== undefined && rawItem.fontName ? metricsFontsByName.get(rawItem.fontName) : null;
                if (ocrFont) {
                    const run = joinOcrWords(items, index, end, rawItem, ocrFont);
                    if (run) {
                        rawItem = run.item;
                        index = run.last;
                    }
                }
                const text = rawItem.str;
                const span = doc.createElement('span');
                textContentItemsStr.push(text);
                textDivs.push(span);
                renderedTextItems.push(rawItem);

                if (text.length > 0) {
                    span.textContent = text;
                    span.setAttribute('role', 'presentation');
                    if (typeof rawItem.dir === 'string' && rawItem.dir.length > 0) {
                        span.dir = rawItem.dir;
                    }

                    const style = rawItem.fontName ? stylesByName[rawItem.fontName] : undefined;
                    const fontFamily = style?.fontFamily || DEFAULT_FONT_FAMILY;
                    const itemTransform = extractValidTransform(rawItem.transform);

                    if (!itemTransform) {
                        throw new Error('Invalid PDF text transform');
                    }
                    const tx = multiplyMatrices(pageMatrix, itemTransform);
                    const [m0, m1, m2, m3, m4, m5] = tx;
                    const horizScale = Math.hypot(m0, m1);
                    const fontHeight = bandHeight ?? (Math.hypot(m2, m3) || horizScale);

                    if (fontHeight > 0) {
                        if (fontHeight < minFontHeight) {
                            minFontHeight = fontHeight;
                        }

                        const isVertical = style?.vertical === true;
                        const isFlippedPage = currentViewport.dontFlip !== true;
                        const determinant = m0 * m3 - m1 * m2;
                        const isMirrored = isFlippedPage ? determinant > 0 : determinant < 0;
                        const scaleXSign = isMirrored ? -1 : 1;

                        let angleRad = isMirrored ? Math.atan2(-m1, -m0) : Math.atan2(m1, m0);
                        if (isVertical) {
                            angleRad += Math.PI / 2;
                        }

                        const metricsFont =
                            !isVertical && rawItem.fontName && rawItem.actualText !== true
                                ? (metricsFontsByName.get(rawItem.fontName) ?? null)
                                : null;
                        // Convert extracted spaceWidth back into the unscaled font domain so
                        // CSS scaleX applies horizontal scaling (e.g. PDF `Tz`) once to both
                        // glyph advances and word spaces.
                        const txScaleX = horizScale > 0 ? horizScale / fontHeight : 1;
                        const wordSpacingDeltaPx =
                            metricsFont && isFiniteNumber(rawItem.spaceWidth) && rawItem.spaceWidth > 0 && text.includes(' ')
                                ? rawItem.spaceWidth / txScaleX - (metricsFont.spaceAdvance / 1000) * fontHeight
                                : 0;
                        const metricsMeasuredWidth = metricsFont
                            ? measureMetricsFontTextWidth(metricsFont, text, fontHeight, wordSpacingDeltaPx)
                            : null;
                        const useMetricsFont = metricsFont !== null && metricsMeasuredWidth !== null;

                        const ascentRatio =
                            bandHeight !== undefined
                                ? OCR_BAND_ASCENT
                                : useMetricsFont
                                  ? resolveMetricsFontBaselineRatio(metricsFont.ascender, metricsFont.descender)
                                  : resolveFontAscentRatio(fontAscentCache, style, ctx, lastFontRef);
                        const fontAscent = fontHeight * ascentRatio;
                        const left = m4 + fontAscent * Math.sin(angleRad);
                        const top = m5 - fontAscent * Math.cos(angleRad);
                        const coordDecimals = useMetricsFont ? 4 : 2;

                        span.style.left = `${formatCssNumber((left / bounds.pageWidth) * 100, coordDecimals)}%`;
                        span.style.top = `${formatCssNumber((top / bounds.pageHeight) * 100, coordDecimals)}%`;
                        span.style.setProperty('--font-height', `${formatCssNumber(fontHeight, coordDecimals)}px`);

                        if (useMetricsFont) {
                            // Width calculations use fractional advances. Rounding
                            // each glyph to a CSS pixel shifts hits in small print.
                            span.style.textRendering = 'geometricPrecision';
                            span.style.fontFamily = `"${metricsFont.familyName}", ${fontFamily}`;
                            if (Math.abs(wordSpacingDeltaPx) > WORD_SPACING_EPSILON_PX) {
                                span.style.setProperty('--word-spacing', `${formatCssNumber(wordSpacingDeltaPx, 4)}px`);
                            }
                        } else if (style?.fontFamily) {
                            span.style.fontFamily = style.fontFamily;
                        }

                        const angleDeg = (angleRad * 180) / Math.PI;
                        let hasTransform = false;
                        if (Math.abs(angleDeg) > ANGLE_EPSILON_DEG) {
                            span.style.setProperty('--rotate', `${formatCssNumber(angleDeg, 2)}deg`);
                            hasTransform = true;
                        }

                        const targetAdvance = isVertical ? rawItem.height : rawItem.width;
                        let scaleX: number | null = scaleXSign < 0 ? -1 : null;
                        const hasVisibleText = /\S/u.test(text);
                        if (useMetricsFont) {
                            const allowSpaceScale =
                                !hasVisibleText &&
                                isFiniteNumber(targetAdvance) &&
                                targetAdvance > 0 &&
                                targetAdvance <= fontHeight * MAX_STANDALONE_SPACE_WIDTH_RATIO;
                            if ((hasVisibleText || allowSpaceScale) && isFiniteNumber(targetAdvance) && targetAdvance > 0) {
                                const ratio = targetAdvance / metricsMeasuredWidth;
                                if (isFiniteNumber(ratio) && ratio > 0 && ratio <= MAX_ASPECT_SCALE_X) {
                                    scaleX = ratio * scaleXSign;
                                }
                            }
                        } else if (hasVisibleText) {
                            const measuredWidth = measureCanvasTextWidth(ctx, text, fontHeight, fontFamily, lastFontRef);
                            if (measuredWidth !== null && isFiniteNumber(targetAdvance) && targetAdvance > 0) {
                                const ratio = targetAdvance / measuredWidth;
                                if (isFiniteNumber(ratio) && ratio > 0 && ratio <= MAX_ASPECT_SCALE_X) {
                                    scaleX = ratio * scaleXSign;
                                }
                            }
                        }

                        if (scaleX !== null && Math.abs(scaleX - 1) > SCALE_EPSILON) {
                            span.style.setProperty('--scale-x', formatCssNumber(scaleX, 4));
                            hasTransform = true;
                        }
                        if (hasTransform) {
                            span.className = 'has-transform';
                        }
                    }

                    currentParent().appendChild(span);
                }

                if (rawItem.hasEOL === true) {
                    const br = doc.createElement('br');
                    br.setAttribute('role', 'presentation');
                    currentParent().appendChild(br);
                }
            }
        }

        return (async () => {
            try {
                if (cancelled) {
                    throw createCancellationError();
                }

                if (textContentSource.styles) {
                    for (const [key, style] of Object.entries(textContentSource.styles)) {
                        stylesByName[key] = style;
                        if (!Object.hasOwn(renderedTextStyles, key)) {
                            renderedTextStyles[key] = {
                                fontFamily: style.fontFamily,
                                ...(style.ascent !== undefined ? { ascent: style.ascent } : {}),
                                ...(style.descent !== undefined ? { descent: style.descent } : {}),
                                ...(style.vertical !== undefined ? { vertical: style.vertical } : {}),
                            };
                        }
                    }
                }

                await prepareMetricsFonts(textContentSource.styles);
                if (cancelled) {
                    throw createCancellationError();
                }

                const items = textContentSource.items;
                const itemCount = Array.isArray(items) ? (findCoincidentLayerEndIndex(items) ?? items.length) : 0;
                if (itemCount > 0) {
                    for (let start = 0; start < itemCount; start += TEXT_LAYER_ITEM_BATCH_SIZE) {
                        if (cancelled) {
                            throw createCancellationError();
                        }
                        const end = Math.min(start + TEXT_LAYER_ITEM_BATCH_SIZE, itemCount);
                        appendItemRange(items, start, end);
                        if (cancelled) {
                            throw createCancellationError();
                        }
                        if (end < itemCount) {
                            await awaitWithAbort(Promise.resolve(yieldControl()), cancelController.signal);
                            if (cancelled) {
                                throw createCancellationError();
                            }
                        }
                    }
                }

                if (cancelled) {
                    throw createCancellationError();
                }
                if (typeof textContentSource.lang === 'string' && textContentSource.lang.trim().length > 0) {
                    container.lang = textContentSource.lang;
                }
                if (sessionFragment.childNodes.length > 0) {
                    container.appendChild(sessionFragment);
                }
                syncFontMetricsVars(currentViewport);
            } catch (error) {
                detachTextZoomListener();
                releaseAcquiredMetricsFonts();
                textDivs.length = 0;
                textContentItemsStr.length = 0;
                renderedTextItems.length = 0;
                throw error;
            }
        })();
    }

    function update(updateOptions: IPdfTextLayerUpdateOptions): void {
        if (cancelled) {
            return;
        }
        updateOptions.onBefore?.();
        currentViewport = updateOptions.viewport;
        syncContainerViewport(currentViewport, false);
    }

    function cancel(): void {
        if (cancelled) {
            return;
        }
        cancelled = true;
        cancelController.abort(createCancellationError());
        detachTextZoomListener();
        releaseAcquiredMetricsFonts();
    }

    return {
        render,
        update,
        cancel,
        textDivs,
        textContentItemsStr,
        textContent,
    };
}
