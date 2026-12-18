import { clamp } from 'es-toolkit/math';
import { requirePageNumber, type TPageNumber } from '@contracts/pageNumbers';
import {
    createPdfViewportGeometryFromLayout,
    getLayoutRowTop,
    resolveLayoutPhysicalScrollOrigin,
    resolveScrollForAnchor,
    resolveScrollForPageRect,
    type IPdfPageLayoutMetrics,
    type IPdfSemanticAnchor,
} from '@app/modules/document-viewer/public';
import { resolveDocumentWheelZoomTarget, type IDocumentWheelInteraction } from '@app/modules/document-viewer/public/viewerRuntime';
import { findPdfPageContainer, pdfViewerDomSelectors } from '@app/modules/pdf-viewer/dom/pdfViewerDom';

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
function projectSurface(element: HTMLElement, from: DOMRect, origin: string) {
    element.style.transformOrigin = origin;
    element.style.willChange = 'transform';
    const effect = new KeyframeEffect(element, [], { fill: 'both' });
    const animation = new Animation(effect);
    animation.currentTime = 0;
    return {
        move(x: number, y: number, scale: number) {
            const transform = `translate3d(${x - from.left}px, ${y - from.top}px, 0) scale(${scale})`;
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
 * Measure the painted page once. While the fingers move, project its position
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
    const painted = findPdfPageContainer(track, page)?.getBoundingClientRect();
    if (!painted) {
        return null;
    }
    const startScale = getPageScale(page);
    const bounds = track.getBoundingClientRect();
    const inset = bounds.top - top + container.scrollTop;
    const { base, gap, paddingTop, paddingBottom } = layout;
    const rowIndex = base.pageRowIndices[page - 1]!;
    const viewport = { width, height, paddingInline: gap, paddingBlockStart: inset };
    const scrollWidth = container.scrollWidth;
    const scrollHeight = container.scrollHeight - inset;
    let cumulativeDelta = 0;
    let scale = startScale;
    let targetAnchor = anchor;

    // Fit Height can start each row at a different scale. Custom zoom uses
    // one absolute scale and keeps the gaps fixed. Project the mounted pages
    // independently only across that transition, including all their layers.
    const mixedRows = continuous && layout.rowScaleMode === 'fit-height' && base.minRowHeight !== base.maxRowHeight;
    const boxes = mixedRows
        ? Array.from(track.querySelectorAll<HTMLElement>(pdfViewerDomSelectors.pageContainer), (element) => {
              const number = requirePageNumber(Number(element.dataset.page));
              return { number, start: getPageScale(number), element, from: element.getBoundingClientRect(), origin: '0 0' };
          })
        : [
              {
                  number: page,
                  start: startScale,
                  element: track,
                  from: painted,
                  origin: `${painted.left - bounds.left}px ${painted.top - bounds.top}px`,
              },
          ];

    // Transformed overflow can otherwise enlarge, then shrink, the native
    // scroll range. WebView treats its own scroll clamp as fresh user input.
    host.style.width = `${scrollWidth}px`;
    host.style.height = `${scrollHeight}px`;
    host.style.overflow = 'clip';
    const surfaces = boxes.map(({ number, start, element, from, origin }) => ({
        number,
        start,
        surface: projectSurface(element, from, origin),
    }));

    function projectPages() {
        // The base has indexed row prefixes. A custom zoom is uniform, so it
        // needs neither a new page array nor the previous scale's rounding.
        const metrics = mixedRows && scale === startScale ? layout : { base, gap, paddingTop, paddingBottom, scale };
        const origin = resolveLayoutPhysicalScrollOrigin(metrics, getLayoutRowTop(metrics, rowIndex), height, null);
        const geometry = createPdfViewportGeometryFromLayout(metrics, viewport, 0, origin);
        if (continuous) {
            const scroll = resolveScrollForAnchor(geometry, targetAnchor);
            for (const { number, start, surface } of surfaces) {
                const rect = geometry.pageRects[number - 1]!;
                surface.move(left + rect.left - scroll.left, top + rect.top - origin - scroll.top, metrics === layout ? 1 : scale / start);
            }
            return;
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
        surfaces[0]!.surface.move(left + spreadBox.left - scroll.left, top + spreadBox.top - scroll.top, scale / startScale);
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
                viewportXFraction: clamp((event.clientX - left) / width, 0, 1),
                viewportYFraction: clamp((event.clientY - top) / height, 0, 1),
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
