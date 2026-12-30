/** Counted in UTF-16 code units, which is what `String.length` measures. */
export const VIEWER_BUG_REPORT_MAX_JSON_CHARS = 256 * 1024;

export const VIEWER_INVARIANT_IDS = [
    'A1-annotation-normalized-drift',
    'A1-annotation-page-containment',
    'A2-note-window-follows-anchor',
    'A2-note-window-over-chrome',
    'C2-renderer-diagnostics-clean',
    'L1-fit-mode-scroll-range',
    'R1-toolbar-page-visible',
    'S0-viewer-settled',
] as const;
export const VIEWER_UNRESOLVED_IDS = ['A2-anchor-offscreen'] as const;

export type TViewerInvariantId = (typeof VIEWER_INVARIANT_IDS)[number];
export type TViewerUnresolvedId = (typeof VIEWER_UNRESOLVED_IDS)[number];
