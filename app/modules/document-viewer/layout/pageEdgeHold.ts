/** Which viewport edges a page fills: no other page shows between it and that edge. */
export interface IPageEdgeHold {
    readonly top: boolean;
    readonly bottom: boolean;
}

/**
 * Reads the edges a page fills. A page fills the top edge when its top is
 * within the gutter of the viewport top, so no page above it shows; likewise
 * the bottom edge.
 */
export function readPageEdgeHold(
    pageInViewport: {
        top: number;
        height: number;
    },
    viewportHeight: number,
    gutter: number,
): IPageEdgeHold | null {
    // Half a pixel covers offsets the browser rounds.
    const top = pageInViewport.top <= gutter + 0.5;
    const bottom = pageInViewport.top + pageInViewport.height >= viewportHeight - gutter - 0.5;
    return top || bottom ? { top, bottom } : null;
}

/**
 * Adjusts the scroll offset of a zoom or fit so the page keeps filling the edges it
 * filled before the change. Zooming out then shows more of that page before any
 * neighbour comes in, and a page that fits entirely sits at the top, where page
 * navigation puts it.
 */
export function holdPageEdges(
    scrollTop: number,
    /** The page in scroll coordinates. */
    page: {
        top: number;
        height: number;
    },
    viewportHeight: number,
    gutter: number,
    hold: IPageEdgeHold,
) {
    const bottomHeld = hold.bottom ? Math.min(scrollTop, page.top + page.height + gutter - viewportHeight) : scrollTop;
    return hold.top ? Math.max(bottomHeld, page.top - gutter) : bottomHeld;
}
