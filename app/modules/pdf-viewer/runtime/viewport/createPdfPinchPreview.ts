import { clamp } from 'es-toolkit/math';
import { requirePageNumber, type TPageNumber } from '@contracts/pageNumbers';
import {
    createPdfViewportGeometryFromLayout,
    getLayoutRowTop,
    scalePdfRowGap,
    resolveLayoutPhysicalScrollOrigin,
    resolveScrollForAnchor,
    resolveScrollForPageRect,
    type IPdfPageLayoutMetrics,
    type IPdfSemanticAnchor,
} from '@app/modules/document-viewer/public';
import { resolveDocumentWheelZoomTarget, type IDocumentWheelInteraction } from '@app/modules/document-viewer/public/viewerRuntime';
import { pdfViewerDomSelectors } from '@app/modules/pdf-viewer/dom/pdfViewerDom';

interface IPdfPinchStart {
    readonly container: HTMLElement;
    readonly layout: IPdfPageLayoutMetrics;
    readonly continuous: boolean;
    readonly clientX: number;
    readonly clientY: number;
    readonly captureAnchor: (point: { x: number; y: number }) => IPdfSemanticAnchor | null;
    readonly getPageScale: (page: TPageNumber) => number;
}

// Only compositor transforms change during a gesture. Setting an inline
// transform on each packet invalidates the layer tree of dense OCR pages.
function projectSurface(element: HTMLElement, from: DOMRect) {
    element.style.transformOrigin = '0 0';
    element.style.willChange = 'transform';
    const effect = new KeyframeEffect(element, [], { fill: 'both' });
    const animation = new Animation(effect);
    animation.currentTime = 0;
    return {
        // The painted page has the rounded size of its start layout; the
        // projected box has the exact size, so each edge lands on its box.
        move(box: { left: number; top: number; width: number; height: number }) {
            const transform = `translate3d(${box.left - from.left}px, ${box.top - from.top}px, 0) scale(${box.width / from.width}, ${box.height / from.height})`;
            effect.setKeyframes({ transform: [transform, transform] });
        },
        clear() {
            animation.cancel();
            element.style.transformOrigin = '';
            element.style.willChange = '';
        },
    };
}

/**
 * Keep the scan, OCR text, highlights and annotations in one coordinate space.
 * Measure the painted pages once. While the fingers move, project each one
 * with the same anchor rules as a relayout, without resizing any page.
 */
export function createPdfPinchPreview({ container, layout, continuous, clientX, clientY, captureAnchor, getPageScale }: IPdfPinchStart) {
    const track = container.querySelector<HTMLElement>('[data-pdf-page-track]');
    const host = track?.closest<HTMLElement>('[data-pdf-viewer-host]');
    if (!track || !host) {
        return null;
    }
    const rect = container.getBoundingClientRect();
    const left = rect.left + container.clientLeft;
    const top = rect.top + container.clientTop;
    const width = container.clientWidth;
    const height = container.clientHeight;
    const anchor = captureAnchor({ x: clientX - left, y: clientY - top });
    if (!anchor || !width || !height) {
        return null;
    }
    const page = requirePageNumber(anchor.page);
    // Project each page separately. Facing columns keep their spacing
    // and Fit Height can give rows different starting scales.
    const boxes = Array.from(
        track.querySelectorAll<HTMLElement>(`${pdfViewerDomSelectors.pageContainer}:not(.page_container--buffered)`),
        (element) => {
            const number = requirePageNumber(Number(element.dataset.page));
            return { number, element, from: element.getBoundingClientRect() };
        },
    );
    const painted = boxes.find(({ number }) => number === page)?.from;
    if (!painted) {
        return null;
    }
    // The anchor already carries the scalable part of a divider offset.
    // Only margins outside the rows need a fixed screen offset.
    const offsetX = clientX - painted.left - anchor.pageXFraction * painted.width;
    const offsetY = anchor.rowGapFraction === undefined ? clientY - painted.top - anchor.pageYFraction * painted.height : 0;
    const startScale = getPageScale(page);
    const inset = track.getBoundingClientRect().top - top + container.scrollTop;
    const { base, gap, paddingTop, paddingBottom } = layout;
    const rowIndex = base.pageRowIndices[page - 1]!;
    const viewport = { width, height, paddingInline: gap, paddingBlockStart: inset };
    const scrollWidth = container.scrollWidth;
    const scrollHeight = container.scrollHeight - inset;
    let cumulativeDelta = 0;
    let scale = startScale;
    let targetAnchor = anchor;

    // Transformed overflow can otherwise enlarge, then shrink, the native
    // scroll range. WebView treats its own scroll clamp as fresh user input.
    host.style.width = `${scrollWidth}px`;
    host.style.height = `${scrollHeight}px`;
    host.style.overflow = 'clip';
    const surfaces = boxes.map(({ number, element, from }) => ({ number, surface: projectSurface(element, from) }));

    // Offset from layout coordinates to the scrolled viewport.
    function resolveShift(geometry: ReturnType<typeof createPdfViewportGeometryFromLayout>, origin: number) {
        if (continuous) {
            const scroll = resolveScrollForAnchor(geometry, targetAnchor);
            return { x: -scroll.left, y: -origin - scroll.top };
        }
        // Paged mode exposes just the active spread, even when a different
        // row sets the document's maximum width.
        const box = geometry.pageRects[page - 1]!;
        const row = geometry.rows[rowIndex]!.rect;
        const spreadWidth = Math.max(width, row.width + 2 * gap);
        const spreadBox = { ...box, left: (spreadWidth - row.width) / 2 + box.left - row.left, top: inset + paddingTop };
        const scroll = resolveScrollForPageRect(
            spreadBox,
            targetAnchor,
            viewport,
            {
                width: spreadWidth,
                height: inset + paddingTop + row.height + paddingBottom,
            },
            paddingTop,
        );
        return { x: spreadBox.left - box.left - scroll.left, y: spreadBox.top - box.top - scroll.top };
    }

    function projectPages() {
        // The base has indexed row prefixes. A custom zoom is uniform, so it
        // needs neither a new page array nor the previous scale's rounding.
        const metrics = scale === startScale ? layout : { base, gap, paddingTop, paddingBottom, scale, rowGap: scalePdfRowGap(gap, scale) };
        const origin = resolveLayoutPhysicalScrollOrigin(metrics, getLayoutRowTop(metrics, rowIndex), height, null);
        const geometry = createPdfViewportGeometryFromLayout(metrics, viewport, 0, origin);
        const shift = resolveShift(geometry, origin);
        for (const { number, surface } of surfaces) {
            const box = geometry.pageRects[number - 1]!;
            surface.move({ ...box, left: left + box.left + shift.x, top: top + box.top + shift.y });
        }
    }

    return {
        update({ event, deltaPx }: IDocumentWheelInteraction) {
            const target = resolveDocumentWheelZoomTarget(startScale, cumulativeDelta, deltaPx);
            cumulativeDelta = target.cumulativeDelta;
            if (target.valid) {
                scale = target.nextZoom;
            }
            targetAnchor = {
                ...anchor,
                ...(anchor.pointerY === undefined ? {} : { pointerY: event.clientY - top }),
                viewportXFraction: clamp((event.clientX - offsetX - left) / width, 0, 1),
                viewportYFraction: clamp((event.clientY - offsetY - top) / height, 0, 1),
            };
            projectPages();
        },
        get anchor() {
            return targetAnchor;
        },
        get zoom() {
            return scale === startScale ? null : scale;
        },
        clear() {
            for (const { surface } of surfaces) {
                surface.clear();
            }
            host.style.overflow = '';
            host.style.width = '';
            host.style.height = '';
        },
    };
}
