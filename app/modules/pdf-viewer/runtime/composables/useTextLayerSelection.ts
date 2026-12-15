import {
    clearPdfSelectionForLayerTeardown,
    hasActiveDomSelection,
} from '@app/modules/pdf-viewer/engine/pdf-selection-cleanup/clearPdfSelectionForLayerTeardown';
import {
    buildSelectionBandRects,
    buildSelectionBandsSvgPath,
    classifySelectionTextAxis,
    type ISelectionClientRect,
    type TSelectionTextAxis,
} from '@app/modules/pdf-viewer/engine/pdf-selection-overlay/buildSelectionBandRects';

const SVG_NS = 'http://www.w3.org/2000/svg';
const SELECTION_RENDERING_CLASS = 'selection-rendering';
const OVERLAY_RESIZE_EPSILON_PX = 0.01;

interface ITextLayerEntry {
    textLayer: HTMLElement;
    endOfContent: HTMLElement;
    selectionLayerHost: HTMLElement | null;
    overlaySvg: SVGSVGElement | null;
    overlayPath: SVGPathElement | null;
    lastPathD: string;
    lastOverlayWidth: number;
    lastOverlayHeight: number;
    observingResize: boolean;
    stopPointerDown: () => void;
}

const textLayers = new Map<HTMLElement, ITextLayerEntry>();
const resizeTargetToEntry = new WeakMap<Element, ITextLayerEntry>();
let stopGlobalSelectionListeners: (() => void) | null = null;
let selectionResizeObserver: ResizeObserver | null = null;
let pendingOverlayFrameId: number | null = null;
let prevRange: Range | null = null;
let isPointerDown = false;
let activeSelectionLayer: HTMLElement | null = null;
let previousSelectionLayer: HTMLElement | null = null;

function reset(entry: ITextLayerEntry) {
    const { textLayer, endOfContent } = entry;
    textLayer.appendChild(endOfContent);
    endOfContent.style.width = '';
    endOfContent.style.height = '';
    textLayer.classList.remove('selecting');
}

function resolveTextLayerFromNode(node: Node | null) {
    if (!node) {
        return null;
    }

    const element = node.nodeType === Node.ELEMENT_NODE ? (node as Element) : node.parentElement;
    return element?.closest('.text-layer') as HTMLElement | null;
}

function resolveSelectionLayerHost(textLayerDiv: HTMLElement): HTMLElement | null {
    const pageContainer = textLayerDiv.closest<HTMLElement>('.page_container');
    return pageContainer?.querySelector<HTMLElement>('.page_selection_layer') ?? null;
}

function resolveLiveSelectionLayerHost(entry: ITextLayerEntry): HTMLElement | null {
    if (
        entry.selectionLayerHost?.isConnected &&
        entry.textLayer.closest<HTMLElement>('.page_container')?.contains(entry.selectionLayerHost)
    ) {
        entry.textLayer.classList.add(SELECTION_RENDERING_CLASS);
        return entry.selectionLayerHost;
    }
    const host = resolveSelectionLayerHost(entry.textLayer);
    if (entry.selectionLayerHost !== host) {
        clearEntryOverlay(entry);
        entry.selectionLayerHost = host;
    }
    if (host) {
        entry.textLayer.classList.add(SELECTION_RENDERING_CLASS);
    } else {
        entry.textLayer.classList.remove(SELECTION_RENDERING_CLASS);
    }
    return host;
}

function safeGetRangeAt(selection: Selection, index: number): Range | null {
    try {
        return selection.getRangeAt(index);
    } catch {
        return null;
    }
}

function rangeIntersectsNode(range: Range, node: Node): boolean {
    try {
        if (typeof range.intersectsNode === 'function') {
            return range.intersectsNode(node);
        }
    } catch {
        return false;
    }
    return node.contains(range.startContainer) || node.contains(range.endContainer);
}

function safeComparePoint(range: Range, node: Node, offset: number): number | null {
    try {
        return range.comparePoint(node, offset);
    } catch {
        return null;
    }
}

function isSelectionActive(selection: Selection | null): selection is Selection {
    return hasActiveDomSelection(selection);
}

function selectionIntersectsTrackedTextLayer(selection: Selection): boolean {
    for (let index = 0; index < selection.rangeCount; index += 1) {
        const range = safeGetRangeAt(selection, index);
        if (!range || range.collapsed) {
            continue;
        }
        for (const textLayer of textLayers.keys()) {
            if (textLayer.isConnected && rangeIntersectsNode(range, textLayer)) {
                return true;
            }
        }
    }
    return false;
}

function parseRotationDegrees(raw: string | null | undefined): number | null {
    if (!raw) {
        return null;
    }
    const trimmed = raw.trim();
    if (!trimmed) {
        return null;
    }
    const degMatch = /^([+-]?(?:\d+\.?\d*|\.\d+))deg$/iu.exec(trimmed);
    if (degMatch?.[1]) {
        return Number(degMatch[1]);
    }
    const radMatch = /^([+-]?(?:\d+\.?\d*|\.\d+))rad$/iu.exec(trimmed);
    if (radMatch?.[1]) {
        return (Number(radMatch[1]) * 180) / Math.PI;
    }
    const turnMatch = /^([+-]?(?:\d+\.?\d*|\.\d+))turn$/iu.exec(trimmed);
    if (turnMatch?.[1]) {
        return Number(turnMatch[1]) * 360;
    }
    const bareNumber = Number(trimmed);
    return Number.isFinite(bareNumber) ? bareNumber : null;
}

function parseInlineTransformRotateDegrees(transform: string): number | null {
    if (!transform) {
        return null;
    }
    const match = /rotate\(\s*([^)]+)\s*\)/iu.exec(transform);
    return match?.[1] ? parseRotationDegrees(match[1]) : null;
}

function isVerticalWritingMode(writingMode: string): boolean {
    return writingMode.startsWith('vertical-') || writingMode.startsWith('sideways-');
}

function resolveLayerMainRotationDegrees(textLayer: HTMLElement): number {
    const attr = textLayer.getAttribute('data-main-rotation');
    if (!attr) {
        return 0;
    }
    const parsed = Number(attr);
    return Number.isFinite(parsed) ? parsed : 0;
}

function resolveTextSpanAxis(node: Node, textLayer: HTMLElement, layerMainRotationDeg: number): TSelectionTextAxis {
    let angle = layerMainRotationDeg;
    let verticalWritingMode = isVerticalWritingMode(textLayer.style.writingMode);
    let current: HTMLElement | null = node.nodeType === Node.ELEMENT_NODE ? (node as HTMLElement) : node.parentElement;

    while (current && current !== textLayer) {
        const rotateVar = parseRotationDegrees(current.style.getPropertyValue('--rotate'));
        if (rotateVar !== null) {
            angle += rotateVar;
        } else {
            const inlineRotate = parseInlineTransformRotateDegrees(current.style.transform);
            if (inlineRotate !== null) {
                angle += inlineRotate;
            }
        }
        if (isVerticalWritingMode(current.style.writingMode)) {
            verticalWritingMode = true;
        }
        current = current.parentElement;
    }

    return classifySelectionTextAxis(angle, verticalWritingMode);
}

function appendRangeRects(target: ISelectionClientRect[], range: Range, axis: TSelectionTextAxis) {
    const rects = range.getClientRects?.();
    if (!rects || rects.length === 0) {
        return;
    }
    for (let index = 0; index < rects.length; index += 1) {
        const rect = rects[index];
        if (!rect || rect.width <= 0 || rect.height <= 0) {
            continue;
        }
        const right = typeof rect.right === 'number' ? rect.right : rect.left + rect.width;
        const bottom = typeof rect.bottom === 'number' ? rect.bottom : rect.top + rect.height;
        target.push({
            left: rect.left,
            top: rect.top,
            right,
            bottom,
            axis,
        });
    }
}

function collectRangeRects(range: Range, entry: ITextLayerEntry): ISelectionClientRect[] {
    const { textLayer, endOfContent } = entry;
    const collected: ISelectionClientRect[] = [];
    const layerMainRotationDeg = resolveLayerMainRotationDegrees(textLayer);
    let subRange: Range | null = null;

    // Fast path: selection contained within a single text node in this layer.
    if (
        range.startContainer === range.endContainer &&
        range.startContainer.nodeType === Node.TEXT_NODE &&
        textLayer.contains(range.startContainer) &&
        !endOfContent.contains(range.startContainer)
    ) {
        const axis = resolveTextSpanAxis(range.startContainer, textLayer, layerMainRotationDeg);
        appendRangeRects(collected, range, axis);
        return collected;
    }

    const walker = document.createTreeWalker(textLayer, NodeFilter.SHOW_TEXT);
    let textNode = walker.nextNode() as Text | null;
    while (textNode) {
        const length = textNode.length;
        if (length > 0 && !endOfContent.contains(textNode)) {
            const endComparison = safeComparePoint(range, textNode, length);
            if (endComparison !== null && endComparison >= 0) {
                const startComparison = safeComparePoint(range, textNode, 0);
                if (startComparison !== null && startComparison > 0) {
                    break;
                }
                const nodeStart = textNode === range.startContainer ? Math.max(0, Math.min(length, range.startOffset)) : 0;
                const nodeEnd = textNode === range.endContainer ? Math.max(0, Math.min(length, range.endOffset)) : length;
                if (nodeEnd > nodeStart) {
                    if (!subRange) {
                        subRange = document.createRange();
                    }
                    subRange.setStart(textNode, nodeStart);
                    subRange.setEnd(textNode, nodeEnd);
                    const axis = resolveTextSpanAxis(textNode, textLayer, layerMainRotationDeg);
                    appendRangeRects(collected, subRange, axis);
                }
            }
        }
        textNode = walker.nextNode() as Text | null;
    }

    return collected;
}

function unobserveEntryResize(entry: ITextLayerEntry) {
    if (entry.observingResize && entry.selectionLayerHost && selectionResizeObserver) {
        selectionResizeObserver.unobserve(entry.selectionLayerHost);
    }
    entry.observingResize = false;
}

function ensureSelectionResizeObserver(): ResizeObserver | null {
    if (typeof ResizeObserver === 'undefined') {
        return null;
    }
    if (!selectionResizeObserver) {
        selectionResizeObserver = new ResizeObserver((entries) => {
            for (const resizeEntry of entries) {
                const tracked = resizeTargetToEntry.get(resizeEntry.target);
                if (!tracked || !tracked.observingResize) {
                    continue;
                }
                const rect = resizeEntry.target.getBoundingClientRect();
                if (
                    Math.abs(rect.width - tracked.lastOverlayWidth) < OVERLAY_RESIZE_EPSILON_PX &&
                    Math.abs(rect.height - tracked.lastOverlayHeight) < OVERLAY_RESIZE_EPSILON_PX
                ) {
                    continue;
                }
                scheduleSelectionOverlayUpdate();
                return;
            }
        });
    }
    return selectionResizeObserver;
}

function observeEntryResize(entry: ITextLayerEntry) {
    if (!entry.selectionLayerHost || entry.observingResize) {
        return;
    }
    const observer = ensureSelectionResizeObserver();
    if (!observer) {
        return;
    }
    resizeTargetToEntry.set(entry.selectionLayerHost, entry);
    observer.observe(entry.selectionLayerHost);
    entry.observingResize = true;
}

function ensureOverlayPath(entry: ITextLayerEntry): SVGPathElement | null {
    if (!entry.selectionLayerHost) {
        return null;
    }
    if (!entry.overlaySvg || !entry.overlayPath) {
        const svg = document.createElementNS(SVG_NS, 'svg');
        svg.setAttribute('class', 'page_selection_layer__svg');
        svg.setAttribute('viewBox', '0 0 1 1');
        svg.setAttribute('preserveAspectRatio', 'none');
        svg.setAttribute('aria-hidden', 'true');

        const path = document.createElementNS(SVG_NS, 'path');
        path.setAttribute('class', 'page_selection_layer__path');
        path.setAttribute('fill-rule', 'nonzero');

        svg.appendChild(path);
        entry.overlaySvg = svg;
        entry.overlayPath = path;
    }
    if (entry.overlaySvg.parentNode !== entry.selectionLayerHost) {
        entry.selectionLayerHost.replaceChildren(entry.overlaySvg);
    }
    return entry.overlayPath;
}

let hasRenderedSelectionOverlay = false;
let hasObservedSelectionEvent = false;

function clearEntryOverlay(entry: ITextLayerEntry) {
    if (entry.overlaySvg?.parentNode) {
        entry.overlaySvg.remove();
    }
    if (entry.overlayPath && entry.lastPathD !== '') {
        entry.overlayPath.removeAttribute('d');
    }
    entry.lastPathD = '';
    entry.lastOverlayWidth = 0;
    entry.lastOverlayHeight = 0;
    unobserveEntryResize(entry);
}

function clearAllSelectionOverlays() {
    hasRenderedSelectionOverlay = false;
    textLayers.forEach((entry) => {
        clearEntryOverlay(entry);
        resolveLiveSelectionLayerHost(entry);
    });
}

function cancelScheduledSelectionOverlayUpdate() {
    if (pendingOverlayFrameId !== null) {
        cancelAnimationFrame(pendingOverlayFrameId);
        pendingOverlayFrameId = null;
    }
}

function renderSelectionOverlays() {
    const selection = document.getSelection();
    if (!isSelectionActive(selection)) {
        if (hasRenderedSelectionOverlay) {
            clearAllSelectionOverlays();
        }
        return;
    }

    let renderedAny = false;
    textLayers.forEach((entry) => {
        const selectionLayerHost = resolveLiveSelectionLayerHost(entry);
        if (!selectionLayerHost || !entry.textLayer.isConnected || !selectionLayerHost.isConnected) {
            clearEntryOverlay(entry);
            return;
        }

        // Each range can have its own unselected gap, even within a single word.
        // Merge runs within ranges, then paint all bands together in one path.
        const bands = [];
        let overlayRect: DOMRect | undefined;
        for (let index = 0; index < selection.rangeCount; index += 1) {
            const range = safeGetRangeAt(selection, index);
            if (!range || range.collapsed || !rangeIntersectsNode(range, entry.textLayer)) {
                continue;
            }
            const rects = collectRangeRects(range, entry);
            // A diagonal span's bounding box can obscure unrelated text.
            if (rects.some((rect) => rect.axis === 'oblique')) {
                clearEntryOverlay(entry);
                entry.textLayer.classList.remove(SELECTION_RENDERING_CLASS);
                return;
            }
            overlayRect ??= selectionLayerHost.getBoundingClientRect();
            for (const band of buildSelectionBandRects(rects, overlayRect)) {
                bands.push(band);
            }
        }
        const pathD = buildSelectionBandsSvgPath(bands);
        if (!overlayRect || !pathD) {
            clearEntryOverlay(entry);
            return;
        }

        const path = ensureOverlayPath(entry);
        if (!path) {
            return;
        }
        renderedAny = true;
        if (entry.lastPathD !== pathD) {
            path.setAttribute('d', pathD);
            entry.lastPathD = pathD;
        }
        entry.lastOverlayWidth = overlayRect.width;
        entry.lastOverlayHeight = overlayRect.height;
        observeEntryResize(entry);
    });
    hasRenderedSelectionOverlay = renderedAny;
}

function scheduleSelectionOverlayUpdate() {
    if (pendingOverlayFrameId !== null) {
        return;
    }
    pendingOverlayFrameId = requestAnimationFrame(() => {
        pendingOverlayFrameId = null;
        renderSelectionOverlays();
    });
}

function syncSelectionOverlayForCurrentSelection(selection: Selection | null) {
    if (!isSelectionActive(selection) || !selectionIntersectsTrackedTextLayer(selection)) {
        cancelScheduledSelectionOverlayUpdate();
        clearAllSelectionOverlays();
        return;
    }
    scheduleSelectionOverlayUpdate();
}

function clearTrackedSelectionLayers() {
    const layersToReset = new Set<HTMLElement>();
    if (activeSelectionLayer) {
        layersToReset.add(activeSelectionLayer);
    }
    if (previousSelectionLayer) {
        layersToReset.add(previousSelectionLayer);
    }

    layersToReset.forEach((layer) => {
        const entry = textLayers.get(layer);
        if (entry) {
            reset(entry);
        }
    });

    activeSelectionLayer = null;
    previousSelectionLayer = null;
}

function isSelectionStartBeingModified(range: Range) {
    return Boolean(
        prevRange &&
        (range.compareBoundaryPoints(Range.END_TO_END, prevRange) === 0 ||
            range.compareBoundaryPoints(Range.START_TO_END, prevRange) === 0),
    );
}

function normalizeSelectionAnchorNode(anchor: Node | null) {
    return anchor?.nodeType === Node.TEXT_NODE ? anchor.parentNode : anchor;
}

function resolvePreviousSelectableAnchor(anchor: Node | null) {
    let candidate = anchor;
    while (candidate && !candidate.previousSibling) {
        candidate = candidate.parentNode;
    }
    if (!candidate) {
        return null;
    }

    candidate = candidate.previousSibling;
    while (candidate && !candidate.childNodes.length) {
        candidate = candidate.previousSibling;
    }
    return candidate;
}

function resolveSelectionSentinelAnchor(range: Range, modifyStart: boolean) {
    const initialAnchor = modifyStart ? range.startContainer : range.endContainer;
    const anchor = normalizeSelectionAnchorNode(initialAnchor);
    return !modifyStart && range.endOffset === 0 ? resolvePreviousSelectableAnchor(anchor) : anchor;
}

function insertSelectionSentinel(endOfContent: HTMLElement, anchor: Node, insertBeforeAnchor: boolean) {
    const anchorElement = anchor as Element;
    const anchorTextLayer = resolveTextLayerFromNode(anchorElement);
    const anchorParent = anchorElement.parentElement;
    if (!anchorTextLayer || !textLayers.has(anchorTextLayer) || !anchorParent || !anchorTextLayer.contains(anchorParent)) {
        return;
    }

    anchorParent.insertBefore(endOfContent, insertBeforeAnchor ? anchor : anchorElement.nextSibling);
}

function updateSelectionSentinel(textLayerDiv: HTMLElement, entry: ITextLayerEntry, range: Range) {
    const { endOfContent } = entry;
    endOfContent.style.width = textLayerDiv.style.width || '100%';
    endOfContent.style.height = textLayerDiv.style.height || '100%';
    // A collapsed caret must not land on the page-sized sentinel: a drag
    // that starts beside a line would then anchor at the end of the page.
    endOfContent.style.userSelect = range.collapsed ? 'none' : 'text';

    const modifyStart = isSelectionStartBeingModified(range);
    const anchor = resolveSelectionSentinelAnchor(range, modifyStart);

    if (!anchor) {
        return;
    }

    insertSelectionSentinel(endOfContent, anchor, modifyStart);
}

function enableGlobalSelectionListener() {
    if (stopGlobalSelectionListeners || typeof document === 'undefined') {
        return;
    }

    const handlePointerDown = (event: PointerEvent) => {
        // Mobile browsers manage native selection handles on touch; moving the
        // page-sized end-of-content sentinel mid-touch disrupts those handles.
        if (event.pointerType === 'touch') {
            isPointerDown = false;
            return;
        }
        isPointerDown = true;
    };

    // A cancelled gesture ends the press as a release does.
    const handlePointerUp = () => {
        isPointerDown = false;
        clearTrackedSelectionLayers();
    };

    const handleWindowBlur = () => {
        isPointerDown = false;
        clearTrackedSelectionLayers();
    };

    const handleKeyup = () => {
        if (!isPointerDown) {
            clearTrackedSelectionLayers();
        }
    };

    const handleSelectionChange = () => {
        const selection = document.getSelection();
        if (!selection || selection.rangeCount === 0) {
            hasObservedSelectionEvent = false;
            clearTrackedSelectionLayers();
            cancelScheduledSelectionOverlayUpdate();
            clearAllSelectionOverlays();
            prevRange = null;
            return;
        }
        hasObservedSelectionEvent = true;

        const range = selection.getRangeAt(0);
        const nextActiveLayer =
            resolveTextLayerFromNode(range.commonAncestorContainer) ??
            resolveTextLayerFromNode(selection.anchorNode) ??
            resolveTextLayerFromNode(selection.focusNode) ??
            activeSelectionLayer ??
            previousSelectionLayer;

        const layersToReset = new Set<HTMLElement>();
        if (activeSelectionLayer && activeSelectionLayer !== nextActiveLayer) {
            layersToReset.add(activeSelectionLayer);
        }
        if (previousSelectionLayer && previousSelectionLayer !== nextActiveLayer && previousSelectionLayer !== activeSelectionLayer) {
            layersToReset.add(previousSelectionLayer);
        }

        layersToReset.forEach((layer) => {
            const entry = textLayers.get(layer);
            if (entry) {
                reset(entry);
            }
        });

        previousSelectionLayer = activeSelectionLayer;
        activeSelectionLayer = nextActiveLayer;

        if (!nextActiveLayer) {
            prevRange = range.cloneRange();
            syncSelectionOverlayForCurrentSelection(selection);
            return;
        }

        // Only a drag in progress needs the page-sized sentinel. A change
        // that arrives after pointerup would cover the page again and
        // swallow the next press.
        const entry = textLayers.get(nextActiveLayer);
        if (entry && isPointerDown) {
            nextActiveLayer.classList.add('selecting');
            updateSelectionSentinel(nextActiveLayer, entry, range);
        }

        prevRange = range.cloneRange();
        syncSelectionOverlayForCurrentSelection(selection);
    };

    document.addEventListener('pointerdown', handlePointerDown);
    document.addEventListener('pointerup', handlePointerUp);
    document.addEventListener('pointercancel', handlePointerUp);
    document.addEventListener('keyup', handleKeyup);
    document.addEventListener('selectionchange', handleSelectionChange);
    const hasWindow = typeof window !== 'undefined';
    if (hasWindow) {
        window.addEventListener('blur', handleWindowBlur);
    }

    stopGlobalSelectionListeners = () => {
        document.removeEventListener('pointerdown', handlePointerDown);
        document.removeEventListener('pointerup', handlePointerUp);
        document.removeEventListener('pointercancel', handlePointerUp);
        document.removeEventListener('keyup', handleKeyup);
        document.removeEventListener('selectionchange', handleSelectionChange);
        if (hasWindow && typeof window !== 'undefined') {
            window.removeEventListener('blur', handleWindowBlur);
        }
    };
}

export function teardownTextLayer(textLayerDiv: HTMLElement) {
    const entry = textLayers.get(textLayerDiv);
    if (entry || textLayerDiv.childElementCount > 0) {
        clearPdfSelectionForLayerTeardown({ target: textLayerDiv });
    }
    if (entry) {
        textLayers.delete(textLayerDiv);
        textLayerDiv.classList.remove('selecting');
        textLayerDiv.classList.remove(SELECTION_RENDERING_CLASS);
        clearEntryOverlay(entry);
        entry.endOfContent.remove();
        entry.stopPointerDown();
    }

    if (activeSelectionLayer === textLayerDiv) {
        activeSelectionLayer = null;
    }
    if (previousSelectionLayer === textLayerDiv) {
        previousSelectionLayer = null;
    }

    if (textLayers.size === 0) {
        cancelScheduledSelectionOverlayUpdate();
        hasRenderedSelectionOverlay = false;
        hasObservedSelectionEvent = false;
        selectionResizeObserver?.disconnect();
        selectionResizeObserver = null;
        if (stopGlobalSelectionListeners) {
            stopGlobalSelectionListeners();
            stopGlobalSelectionListeners = null;
        }
        prevRange = null;
        return;
    }

    // Avoid synchronous document.getSelection().isCollapsed layout flushes when
    // no selection overlay is active or scheduled.
    if ((hasRenderedSelectionOverlay || pendingOverlayFrameId !== null) && !isSelectionActive(document.getSelection())) {
        cancelScheduledSelectionOverlayUpdate();
        clearAllSelectionOverlays();
    }
}

/**
 * Re-binds a tracked text layer to its mounted `.page_selection_layer` host
 * after staged swap-in or in-place viewport update, and refreshes any active
 * selection overlay.
 */
export function syncTextLayerSelectionHost(textLayerDiv: HTMLElement) {
    const entry = textLayers.get(textLayerDiv);
    if (!entry) {
        return;
    }
    const host = resolveLiveSelectionLayerHost(entry);
    if (host && (hasObservedSelectionEvent || hasRenderedSelectionOverlay || activeSelectionLayer !== null)) {
        const selection = document.getSelection();
        if (isSelectionActive(selection) && selectionIntersectsTrackedTextLayer(selection)) {
            scheduleSelectionOverlayUpdate();
        }
    }
}

/** Selection behavior of a complete text layer; the layer's teardown ends it. */
export function setupTextLayer(textLayerDiv: HTMLElement) {
    if (textLayers.has(textLayerDiv)) {
        teardownTextLayer(textLayerDiv);
    }
    const endOfContent = document.createElement('div');
    endOfContent.className = 'end-of-content';
    textLayerDiv.appendChild(endOfContent);

    const selectionLayerHost = resolveSelectionLayerHost(textLayerDiv);
    if (selectionLayerHost) {
        textLayerDiv.classList.add(SELECTION_RENDERING_CLASS);
    }

    const handleTextLayerPointerDown = (event: PointerEvent) => {
        if (event.pointerType === 'touch') {
            return;
        }
        // The last drag left the sentinel selectable; clear that
        // before this press places its caret over the whole page.
        endOfContent.style.userSelect = 'none';
        textLayerDiv.classList.add('selecting');
    };
    textLayerDiv.addEventListener('pointerdown', handleTextLayerPointerDown);
    const stopPointerDown = () => {
        textLayerDiv.removeEventListener('pointerdown', handleTextLayerPointerDown);
    };
    textLayers.set(textLayerDiv, {
        textLayer: textLayerDiv,
        endOfContent,
        selectionLayerHost,
        overlaySvg: null,
        overlayPath: null,
        lastPathD: '',
        lastOverlayWidth: 0,
        lastOverlayHeight: 0,
        observingResize: false,
        stopPointerDown,
    });
    enableGlobalSelectionListener();

    // Defer selection-overlay sync to rAF when a selection may exist instead of
    // forcing synchronous Blink layout immediately after inserting text spans.
    if (selectionLayerHost && (hasObservedSelectionEvent || hasRenderedSelectionOverlay || activeSelectionLayer !== null)) {
        scheduleSelectionOverlayUpdate();
    }
}
