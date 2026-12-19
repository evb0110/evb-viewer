const DOCUMENT_PAGE_ANCHOR_SELECTOR = '[data-document-page-number]';

export interface IDocumentViewportResizeAnchor {
    readonly pageNumber: number;
    readonly pageRatioX: number;
    readonly pageRatioY: number;
    readonly rowGapFraction?: number;
    readonly viewportRatioX: number;
    readonly viewportRatioY: number;
}

export interface IDocumentViewportResizeAnchorOptions {
    readonly viewportPoint?: {
        x: number;
        y: number;
    };
}

function clampRatio(value: number) {
    return Math.max(0, Math.min(1, value));
}

function readPageNumber(element: HTMLElement) {
    const pageNumber = Number.parseInt(element.dataset.documentPageNumber ?? '', 10);
    return Number.isFinite(pageNumber) && pageNumber > 0 ? pageNumber : null;
}

function distanceFromPoint(rect: DOMRect, x: number, y: number) {
    const horizontal = x < rect.left ? rect.left - x : x > rect.right ? x - rect.right : 0;
    const vertical = y < rect.top ? rect.top - y : y > rect.bottom ? y - rect.bottom : 0;
    return Math.hypot(horizontal, vertical);
}

/** Captures a semantic point inside the page nearest the supplied point or viewport centre. */
export function captureDocumentViewportResizeAnchor(
    viewport: HTMLElement,
    options?: IDocumentViewportResizeAnchorOptions,
): IDocumentViewportResizeAnchor | null {
    const viewportRect = viewport.getBoundingClientRect();
    if (viewport.clientWidth <= 0 || viewport.clientHeight <= 0) {
        return null;
    }
    const viewportRatioX = clampRatio((options?.viewportPoint?.x ?? viewport.clientWidth / 2) / viewport.clientWidth);
    const viewportRatioY = clampRatio((options?.viewportPoint?.y ?? viewport.clientHeight / 2) / viewport.clientHeight);
    const anchorX = viewportRect.left + viewport.clientLeft + viewport.clientWidth * viewportRatioX;
    const anchorY = viewportRect.top + viewport.clientTop + viewport.clientHeight * viewportRatioY;
    const candidates = Array.from(viewport.querySelectorAll<HTMLElement>(DOCUMENT_PAGE_ANCHOR_SELECTOR)).flatMap((element) => {
        const pageNumber = readPageNumber(element);
        const rect = element.getBoundingClientRect();
        return pageNumber !== null && rect.width > 0 && rect.height > 0
            ? [
                  {
                      pageNumber,
                      rect,
                  },
              ]
            : [];
    });
    const candidate = candidates.reduce<(typeof candidates)[number] | null>(
        (nearest, current) =>
            nearest === null || distanceFromPoint(current.rect, anchorX, anchorY) < distanceFromPoint(nearest.rect, anchorX, anchorY)
                ? current
                : nearest,
        null,
    );
    if (!candidate) {
        return null;
    }
    // A point in a gap or margin stands for the nearest page edge, which
    // stays where it is shown: placing the anchor again must not pull the
    // edge under the point.
    const { rect } = candidate;
    const pageX = Math.max(rect.left, Math.min(rect.right, anchorX));
    const pageY = Math.max(rect.top, Math.min(rect.bottom, anchorY));
    // Only a point between mounted rows scales with the divider. Keep
    // outside margins and the space beside a shorter facing page fixed.
    const offset = anchorY - pageY;
    let rowGapFraction: number | undefined;
    if (offset && options?.viewportPoint) {
        const above = Math.max(...candidates.map(({ rect: box }) => (box.top <= anchorY ? box.bottom : -Infinity)));
        const below = Math.min(...candidates.map(({ rect: box }) => (box.top >= anchorY ? box.top : Infinity)));
        if (Number.isFinite(below - above) && above < anchorY && (pageY === above || pageY === below)) {
            rowGapFraction = offset / (below - above);
        }
    }
    return Object.freeze({
        ...(rowGapFraction === undefined ? {} : { rowGapFraction }),
        pageNumber: candidate.pageNumber,
        pageRatioX: clampRatio((pageX - rect.left) / rect.width),
        pageRatioY: clampRatio((pageY - rect.top) / rect.height),
        viewportRatioX: pageX === anchorX ? viewportRatioX : clampRatio((pageX - anchorX) / viewport.clientWidth + viewportRatioX),
        viewportRatioY: pageY === anchorY ? viewportRatioY : clampRatio((pageY - anchorY) / viewport.clientHeight + viewportRatioY),
    });
}
