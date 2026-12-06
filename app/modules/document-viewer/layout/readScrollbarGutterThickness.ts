function readPx(value: string | undefined) {
    return Number.parseFloat(value ?? '') || 0;
}

/**
 * The thickness of one classic scrollbar, read from the stable gutter a
 * viewport reserves for its vertical bar. `scrollbar-gutter: stable
 * both-edges` reserves that gutter on both sides, so the width the gutters take
 * from the client box is twice the bar. Overlay scrollbars reserve none.
 */
export function readScrollbarGutterThickness(viewport: HTMLElement) {
    const style = typeof getComputedStyle === 'function' ? getComputedStyle(viewport) : null;
    const offsetWidth = typeof viewport.offsetWidth === 'number' ? viewport.offsetWidth : viewport.clientWidth;
    const gutters = offsetWidth - viewport.clientWidth - readPx(style?.borderLeftWidth) - readPx(style?.borderRightWidth);
    const edges = style?.getPropertyValue('scrollbar-gutter').includes('both-edges') ? 2 : 1;
    return Math.max(0, gutters / edges);
}
