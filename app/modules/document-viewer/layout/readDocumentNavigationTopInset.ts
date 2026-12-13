/** Read the shell's physical clearance only when placing an explicit navigation. */
export function readDocumentNavigationTopInset(viewport: HTMLElement) {
    const value = Number.parseFloat(viewport.ownerDocument.defaultView?.getComputedStyle(viewport).scrollPaddingBlockStart ?? '');
    return Number.isFinite(value) ? Math.max(0, Math.min(value, viewport.clientHeight)) : 0;
}
