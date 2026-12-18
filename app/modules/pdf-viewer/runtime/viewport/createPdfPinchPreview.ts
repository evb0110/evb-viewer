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
import { findPdfPageContainer } from '@app/modules/pdf-viewer/dom/pdfViewerDom';

interface IPdfPinchStart {
    readonly container: HTMLElement;
    readonly layout: IPdfPageLayoutMetrics;
    readonly continuous: boolean;
    readonly clientX: number;
    readonly clientY: number;
    readonly captureAnchor: (point: { x: number; y: number }) => IPdfSemanticAnchor | null;
    readonly getPageScale: (page: TPageNumber) => number;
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

    // Transformed overflow can otherwise enlarge, then shrink, the native
    // scroll range. WebView treats its own scroll clamp as fresh user input.
    host.style.width = `${scrollWidth}px`;
    host.style.height = `${scrollHeight}px`;
    host.style.overflow = 'clip';
    track.style.transformOrigin = `${painted.left - bounds.left}px ${painted.top - bounds.top}px`;
    track.style.willChange = 'transform';

    // Keep a single transform on the compositor. Rewriting inline transforms
    // makes Blink rebuild the layer tree for thousands of OCR spans per move.
    // The fingers supply every position, so the animation never plays.
    const effect = new KeyframeEffect(track, [], { fill: 'both' });
    const animation = new Animation(effect);
    animation.currentTime = 0;

    function projectPage() {
        // The base has indexed row prefixes. A custom zoom is uniform, so it
        // needs neither a new page array nor the previous scale's rounding.
        const metrics = { base, gap, paddingTop, paddingBottom, scale };
        const origin = resolveLayoutPhysicalScrollOrigin(metrics, getLayoutRowTop(metrics, rowIndex), height, null);
        const geometry = createPdfViewportGeometryFromLayout(metrics, viewport, 0, origin);
        const box = geometry.pageRects[page - 1]!;
        if (continuous) {
            const scroll = resolveScrollForAnchor(geometry, targetAnchor);
            return { x: box.left - scroll.left, y: box.top - origin - scroll.top };
        }
        // Paged mode exposes just the active spread, even when a different
        // row sets the document's maximum width.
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
        return { x: spreadBox.left - scroll.left, y: spreadBox.top - scroll.top };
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
            const position = projectPage();
            const dx = position.x - (painted.left - left);
            const dy = position.y - (painted.top - top);
            const transform = `translate3d(${dx}px, ${dy}px, 0) scale(${scale / startScale})`;
            effect.setKeyframes({ transform: [transform, transform] });
        },
        get anchor() {
            return targetAnchor;
        },
        get zoom() {
            return scale === startScale ? null : scale;
        },
        clear() {
            animation.cancel();
            host.style.overflow = '';
            host.style.width = '';
            host.style.height = '';
            track.style.transformOrigin = '';
            track.style.willChange = '';
        },
    };
}
