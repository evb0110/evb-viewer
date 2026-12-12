import { useStorage } from '@vueuse/core';
import { clamp } from 'es-toolkit/math';
import type { IResizablePanelBounds } from '@app/composables/useResizablePanelWidth';
import { STORAGE_KEYS } from '@app/constants/storageKeys';
import { getLocalStorageForVueUse } from '@app/utils/localStorage';

interface IScanCleanupPanelWidthLimits {
    DEFAULT_WIDTH: number;
    MIN_WIDTH: number;
    MAX_WIDTH: number;
}

export const SCAN_CLEANUP_SETTINGS_WIDTH = {
    DEFAULT_WIDTH: 320,
    MIN_WIDTH: 240,
    MAX_WIDTH: 480,
} as const satisfies IScanCleanupPanelWidthLimits;

export const SCAN_CLEANUP_PAGE_LIST_WIDTH = {
    DEFAULT_WIDTH: 192,
    MIN_WIDTH: 128,
    MAX_WIDTH: 520,
} as const satisfies IScanCleanupPanelWidthLimits;

// Each rail carries a sash (--app-editor-sash-width), and the preview between
// the rails keeps a width still wide enough to judge a page by.
const SASH_WIDTH = 6;
const PREVIEW_MIN_WIDTH = 360;

/**
 * The settings rail is measured against the whole workspace, keeping room for
 * the narrowest page list, so the page list is the panel that gives way first.
 */
export const SCAN_CLEANUP_SETTINGS_BOUNDS: IResizablePanelBounds = {
    minWidth: SCAN_CLEANUP_SETTINGS_WIDTH.MIN_WIDTH,
    maxWidth: SCAN_CLEANUP_SETTINGS_WIDTH.MAX_WIDTH,
    minNeighborWidth: SCAN_CLEANUP_PAGE_LIST_WIDTH.MIN_WIDTH + SASH_WIDTH + PREVIEW_MIN_WIDTH + SASH_WIDTH,
};

/**
 * The page list is measured against the workspace minus the settings column
 * (see `resolveScanCleanupPageListContainerWidth`), so it keeps only the
 * preview beside it.
 */
export const SCAN_CLEANUP_PAGE_LIST_BOUNDS: IResizablePanelBounds = {
    minWidth: SCAN_CLEANUP_PAGE_LIST_WIDTH.MIN_WIDTH,
    maxWidth: SCAN_CLEANUP_PAGE_LIST_WIDTH.MAX_WIDTH,
    minNeighborWidth: PREVIEW_MIN_WIDTH + SASH_WIDTH,
};

export function resolveScanCleanupPageListContainerWidth(workspaceWidth: number, settingsWidth: number) {
    return workspaceWidth - settingsWidth - SASH_WIDTH;
}

function normalizePanelWidth(value: unknown, limits: IScanCleanupPanelWidthLimits) {
    return typeof value === 'number' && Number.isFinite(value)
        ? Math.round(clamp(value, limits.MIN_WIDTH, limits.MAX_WIDTH))
        : limits.DEFAULT_WIDTH;
}

export function normalizeScanCleanupSettingsWidth(value: unknown) {
    return normalizePanelWidth(value, SCAN_CLEANUP_SETTINGS_WIDTH);
}

export function normalizeScanCleanupPageListWidth(value: unknown) {
    return normalizePanelWidth(value, SCAN_CLEANUP_PAGE_LIST_WIDTH);
}

function usePanelWidth(key: string, limits: IScanCleanupPanelWidthLimits) {
    const width = useStorage(key, limits.DEFAULT_WIDTH, getLocalStorageForVueUse());
    // A stored value may come from an older build or a hand edit, so it is
    // normalized on load rather than trusted.
    const normalized = normalizePanelWidth(width.value, limits);
    if (width.value !== normalized) {
        width.value = normalized;
    }
    return width;
}

/**
 * The widths the user gave the Scan Cleanup rails, shared by every Scan
 * Cleanup workspace and its loading skeleton. They are layout preferences, not
 * cleanup settings, so they stay out of the settings file that Reset and the
 * changed settings summary compare against the defaults.
 */
export function useScanCleanupSettingsWidth() {
    return usePanelWidth(STORAGE_KEYS.SCAN_CLEANUP_SETTINGS_WIDTH, SCAN_CLEANUP_SETTINGS_WIDTH);
}

export function useScanCleanupPageListWidth() {
    return usePanelWidth(STORAGE_KEYS.SCAN_CLEANUP_PAGE_LIST_WIDTH, SCAN_CLEANUP_PAGE_LIST_WIDTH);
}

/**
 * The settings column as the loading skeleton lays it out before the workspace
 * can measure itself: the same bounds the workspace applies, resolved by CSS
 * against the container, so the loaded rail replaces the skeleton in place.
 */
export function resolveScanCleanupSettingsColumnCss(preferredWidth: number) {
    const { minWidth, minNeighborWidth } = SCAN_CLEANUP_SETTINGS_BOUNDS;
    return `max(${String(minWidth)}px, min(${String(normalizeScanCleanupSettingsWidth(preferredWidth))}px, 100cqw - ${String(minNeighborWidth)}px))`;
}

/** The page list column of the loading skeleton, beside its settings column. */
export function resolveScanCleanupPageListColumnCss(preferredWidth: number, settingsColumnCss: string) {
    const { minWidth, minNeighborWidth } = SCAN_CLEANUP_PAGE_LIST_BOUNDS;
    return `max(${String(minWidth)}px, min(${String(normalizeScanCleanupPageListWidth(preferredWidth))}px, 100cqw - ${settingsColumnCss} - ${String(SASH_WIDTH + minNeighborWidth)}px))`;
}
