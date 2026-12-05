// @vitest-environment happy-dom

import {afterEach, beforeEach, describe, expect, it} from 'vitest';
import {createApp, defineComponent, h, nextTick, type Ref} from 'vue';
import {STORAGE_KEYS} from '@app/constants/storageKeys';
import {SCAN_CLEANUP_SETTINGS_WIDTH, useScanCleanupSettingsWidth} from '@app/modules/scan-cleanup/composables/useScanCleanupSettingsWidth';

const KEY = STORAGE_KEYS.SCAN_CLEANUP_SETTINGS_WIDTH;
let unmountHost: (() => void) | null = null;

function mountWidth() {
    let width: Ref<number> | null = null;
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => {
                width = useScanCleanupSettingsWidth();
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
