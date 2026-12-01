import {useStorage} from '@vueuse/core';
import {clamp} from 'es-toolkit/math';
import type {IResizablePanelBounds} from '@app/composables/useResizablePanelWidth';
import {STORAGE_KEYS} from '@app/constants/storageKeys';
import {getLocalStorageForVueUse} from '@app/utils/localStorage';

export const SCAN_CLEANUP_SETTINGS_WIDTH = {
    DEFAULT_WIDTH: 320,
    MIN_WIDTH: 240,
    MAX_WIDTH: 480,
} as const;

// Beside the settings the workspace keeps its page list (12rem = 192px), a
// 360px preview still wide enough to judge a page by, and the 6px sash
// (--app-editor-sash-width), so a wide rail never crushes the page.
export const SCAN_CLEANUP_SETTINGS_BOUNDS: IResizablePanelBounds = {
    minWidth: SCAN_CLEANUP_SETTINGS_WIDTH.MIN_WIDTH,
    maxWidth: SCAN_CLEANUP_SETTINGS_WIDTH.MAX_WIDTH,
    minNeighborWidth: 558,
};

export function normalizeScanCleanupSettingsWidth(value: unknown) {
    return typeof value === 'number' && Number.isFinite(value)
        ? Math.round(clamp(value, SCAN_CLEANUP_SETTINGS_WIDTH.MIN_WIDTH, SCAN_CLEANUP_SETTINGS_WIDTH.MAX_WIDTH))
        : SCAN_CLEANUP_SETTINGS_WIDTH.DEFAULT_WIDTH;
}

/**
 * The width the user gave the settings rail, shared by every Scan Cleanup
 * workspace and its loading skeleton. It is a layout preference, not a cleanup
 * setting, so it stays out of the settings file that Reset and the changed
 * settings summary compare against the defaults.
 */
export function useScanCleanupSettingsWidth() {
    const width = useStorage(
        STORAGE_KEYS.SCAN_CLEANUP_SETTINGS_WIDTH,
        SCAN_CLEANUP_SETTINGS_WIDTH.DEFAULT_WIDTH,
        getLocalStorageForVueUse(),
    );
    // A stored value may come from an older build or a hand edit, so it is
    // normalized on load rather than trusted.
    const normalized = normalizeScanCleanupSettingsWidth(width.value);
    if (width.value !== normalized) {
        width.value = normalized;
    }
    return width;
}

/**
 * The settings column as the loading skeleton lays it out before the workspace
 * can measure itself: the same bounds the workspace applies, resolved by CSS
 * against the container, so the loaded rail replaces the skeleton in place.
 */
export function resolveScanCleanupSettingsColumnCss(preferredWidth: number) {
    const {minWidth, minNeighborWidth} = SCAN_CLEANUP_SETTINGS_BOUNDS;
    return `max(${String(minWidth)}px, min(${String(normalizeScanCleanupSettingsWidth(preferredWidth))}px, 100cqw - ${String(minNeighborWidth)}px))`;
}
