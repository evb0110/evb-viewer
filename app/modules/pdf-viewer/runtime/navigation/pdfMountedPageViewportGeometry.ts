import { requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';

import { clamp } from 'es-toolkit/math';
import {
    readDocumentNavigationTopInset,
    readPageEdgeHold,
    resolveScrollForPageRect,
    type IPdfSemanticAnchor,
} from '@app/modules/document-viewer/public';
import { getRequestAnchor } from '@app/modules/pdf-viewer/runtime/navigation/pdfNavigationRequestAnchors';

type TViewportSize = Readonly<{
    width: number;
    height: number;
}>;

function getMountedPageElement(container: HTMLElement, pageNumber: TPageNumber) {
    return container.querySelector<HTMLElement>(`.page_container[data-page="${String(Math.max(1, Math.trunc(pageNumber)))}"]`);
}

/** The viewport edges the mounted page fills now, read from the DOM before a layout change. */
export function readMountedPageEdgeHold(container: HTMLElement, pageNumber: TPageNumber, gutter: number) {
    const rect = getMountedPageElement(container, pageNumber)?.getBoundingClientRect();
    if (!rect || rect.height <= 0 || container.clientHeight <= 0) {
        return null;
    }
    const clientTop = container.getBoundingClientRect().top + container.clientTop;
    return readPageEdgeHold({ top: rect.top - clientTop, height: rect.height }, container.clientHeight, gutter);
}

export function hasMeasurableMountedPage(container: HTMLElement, pageNumber: TPageNumber) {
    const rect = getMountedPageElement(container, pageNumber)?.getBoundingClientRect();
    return rect !== undefined && rect.width > 0 && rect.height > 0;
}

/** `viewport` is the client size the view is read and placed in. */
export function resolvePagedAnchorFromViewport(
    container: HTMLElement,
    viewport: TViewportSize,
    pageNumber: TPageNumber,
    viewportFraction = {
        x: 0.5,
        y: 0.5,
    },
): IPdfSemanticAnchor {
    const page = requirePageNumber(Math.max(1, Math.trunc(pageNumber)));
    const element = getMountedPageElement(container, page);
    if (!element) {
        return getRequestAnchor(undefined, page);
    }
    const viewportRect = container.getBoundingClientRect();
    const pageRect = element.getBoundingClientRect();
    const x = viewportRect.left + (container.clientLeft || 0) + viewport.width * viewportFraction.x;
    const y = viewportRect.top + (container.clientTop || 0) + viewport.height * viewportFraction.y;
    return {
        page,
        pageXFraction: clamp((x - pageRect.left) / Math.max(1, pageRect.width), 0, 1),
        pageYFraction: clamp((y - pageRect.top) / Math.max(1, pageRect.height), 0, 1),
        viewportXFraction: clamp(viewportFraction.x, 0, 1),
        viewportYFraction: clamp(viewportFraction.y, 0, 1),
        affinity: 'center',
    };
}

export function resolvePagedScrollForAnchor(
    container: HTMLElement,
    viewport: TViewportSize,
    anchor: IPdfSemanticAnchor,
    scaledMargin: number,
) {
    const element = getMountedPageElement(container, requirePageNumber(anchor.page));
    if (!element) {
        return {
            left: container.scrollLeft,
            top: container.scrollTop,
        };
    }
    const viewportRect = container.getBoundingClientRect();
    const pageRect = element.getBoundingClientRect();
    return resolveScrollForPageRect(
        {
            left: container.scrollLeft + pageRect.left - (viewportRect.left + (container.clientLeft || 0)),
            top: container.scrollTop + pageRect.top - (viewportRect.top + (container.clientTop || 0)),
            width: pageRect.width,
            height: pageRect.height,
        },
        anchor,
        viewport,
        {
            width: container.scrollWidth,
            height: container.scrollHeight,
        },
        scaledMargin,
        readDocumentNavigationTopInset(container),
    );
}
