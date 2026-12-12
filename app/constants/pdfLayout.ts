export const SIDEBAR = {
    DEFAULT_WIDTH: 272,
    MIN_WIDTH: 220,
    MAX_WIDTH: 520,
    RESIZER_WIDTH: 8,
    MIN_VIEWER_WIDTH: 320,
    KEYBOARD_STEP: 16,
} as const;

export const ZOOM = {
    STEP: 0.25,
    MIN: 0.1,
    MAX: 10,
    PRESETS: [
        {
            value: 0.5,
            label: '50%',
        },
        {
            value: 0.75,
            label: '75%',
        },
        {
            value: 1,
            label: '100%',
        },
        {
            value: 1.25,
            label: '125%',
        },
        {
            value: 1.5,
            label: '150%',
        },
        {
            value: 2,
            label: '200%',
        },
        {
            value: 3,
            label: '300%',
        },
    ],
} as const;

export interface INoteWindowLayoutConstants {
    readonly MARGIN: number;
    readonly MIN_WIDTH: number;
    readonly MIN_HEIGHT: number;
    readonly DEFAULT_WIDTH: number;
    readonly DEFAULT_HEIGHT: number;
    readonly DEFAULT_Z_INDEX: number;
    readonly ACTIVE_Z_INDEX_BASE: number;
    readonly ACTIVE_Z_INDEX_SLOTS: number;
    readonly ANCHOR_Z_INDEX_BASE: number;
    readonly ANCHOR_Z_INDEX_SLOTS: number;
    readonly MARKER_DRAG_TOOLTIP_RELEASE_MS: number;
}

export const NOTE_WINDOW: INoteWindowLayoutConstants = {
    MARGIN: 8,
    MIN_WIDTH: 260,
    MIN_HEIGHT: 240,
    DEFAULT_WIDTH: 380,
    DEFAULT_HEIGHT: 360,
    DEFAULT_Z_INDEX: 55,
    ACTIVE_Z_INDEX_BASE: 90,
    ACTIVE_Z_INDEX_SLOTS: 8,
    ANCHOR_Z_INDEX_BASE: 25,
    ANCHOR_Z_INDEX_SLOTS: 8,
    MARKER_DRAG_TOOLTIP_RELEASE_MS: 80,
};

export function resolveNoteWindowAnchorZIndex(order: number) {
    const normalizedOrder = Number.isFinite(order) ? Math.max(0, Math.trunc(order)) : 0;
    return NOTE_WINDOW.ANCHOR_Z_INDEX_BASE + Math.min(normalizedOrder, NOTE_WINDOW.ANCHOR_Z_INDEX_SLOTS - 1);
}
