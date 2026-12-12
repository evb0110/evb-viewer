// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createApp, defineComponent, h, nextTick, type Ref } from 'vue';
import { STORAGE_KEYS } from '@app/constants/storageKeys';
import { resolvePanelEffectiveMaxWidth } from '@app/composables/useResizablePanelWidth';
import {
    resolveScanCleanupPageListContainerWidth,
    SCAN_CLEANUP_PAGE_LIST_BOUNDS,
    SCAN_CLEANUP_PAGE_LIST_WIDTH,
    SCAN_CLEANUP_SETTINGS_BOUNDS,
    SCAN_CLEANUP_SETTINGS_WIDTH,
    useScanCleanupPageListWidth,
    useScanCleanupSettingsWidth,
} from '@app/modules/scan-cleanup/composables/useScanCleanupPanelWidths';

const KEY = STORAGE_KEYS.SCAN_CLEANUP_SETTINGS_WIDTH;
const PAGE_LIST_KEY = STORAGE_KEYS.SCAN_CLEANUP_PAGE_LIST_WIDTH;
let unmountHost: (() => void) | null = null;

function mountWidth(useWidth: () => Ref<number> = useScanCleanupSettingsWidth) {
    let width: Ref<number> | null = null;
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => {
                width = useWidth();
                return () => h('div');
            },
        }),
    );
    app.mount(host);
    unmountHost = () => {
        app.unmount();
        host.remove();
        unmountHost = null;
    };
    return width!;
}

beforeEach(() => {
    localStorage.clear();
});

afterEach(() => {
    unmountHost?.();
});

describe('scan cleanup settings width', () => {
    it('keeps a width the user set for the next workspace', async () => {
        const width = mountWidth();
        width.value = 380;
        await nextTick();
        unmountHost?.();

        expect(localStorage.getItem(KEY)).toBe('380');
        expect(mountWidth().value).toBe(380);
    });

    it.each([
        ['9999', SCAN_CLEANUP_SETTINGS_WIDTH.MAX_WIDTH],
        ['wide', SCAN_CLEANUP_SETTINGS_WIDTH.DEFAULT_WIDTH],
    ])('loads a stored %s as %s and saves the normalized width', async (stored, expected) => {
        localStorage.setItem(KEY, stored);

        expect(mountWidth().value).toBe(expected);
        await nextTick();
        expect(localStorage.getItem(KEY)).toBe(String(expected));
    });
});

describe('scan cleanup page list width', () => {
    it('keeps the page list width apart from the settings width', async () => {
        const width = mountWidth(useScanCleanupPageListWidth);
        expect(width.value).toBe(SCAN_CLEANUP_PAGE_LIST_WIDTH.DEFAULT_WIDTH);
        width.value = 300;
        await nextTick();
        unmountHost?.();

        expect(localStorage.getItem(PAGE_LIST_KEY)).toBe('300');
        expect(localStorage.getItem(KEY)).toBeNull();
        expect(mountWidth(useScanCleanupPageListWidth).value).toBe(300);
    });

    it('loads an out-of-range stored width as the nearest bound', () => {
        localStorage.setItem(PAGE_LIST_KEY, '12');

        expect(mountWidth(useScanCleanupPageListWidth).value).toBe(SCAN_CLEANUP_PAGE_LIST_WIDTH.MIN_WIDTH);
    });

    it('lets both rails grow only while the preview keeps its width', () => {
        // A rail at its widest leaves the page list its narrowest width.
        const workspace = 900;
        const settingsMax = resolvePanelEffectiveMaxWidth(workspace, SCAN_CLEANUP_SETTINGS_BOUNDS);
        const pageListMax = resolvePanelEffectiveMaxWidth(
            resolveScanCleanupPageListContainerWidth(workspace, settingsMax),
            SCAN_CLEANUP_PAGE_LIST_BOUNDS,
        );
        const sashes = 12;
        const previewMin = 360;

        expect(pageListMax).toBe(SCAN_CLEANUP_PAGE_LIST_WIDTH.MIN_WIDTH);
        expect(workspace - settingsMax - pageListMax - sashes).toBeGreaterThanOrEqual(previewMin);

        // With the default settings rail, the page list takes the rest.
        const settings = SCAN_CLEANUP_SETTINGS_WIDTH.DEFAULT_WIDTH;
        const roomyPageListMax = resolvePanelEffectiveMaxWidth(
            resolveScanCleanupPageListContainerWidth(workspace, settings),
            SCAN_CLEANUP_PAGE_LIST_BOUNDS,
        );
        expect(workspace - settings - roomyPageListMax - sashes).toBe(previewMin);
    });
});
