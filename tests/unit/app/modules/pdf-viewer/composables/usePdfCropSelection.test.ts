// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, ref } from 'vue';
import { usePdfCropSelection } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCropSelection';

function createPageEl(page: number, rect: DOMRect, buffered = false) {
    const el = document.createElement('div');
    el.className = buffered ? 'page_container page_container--buffered' : 'page_container';
    el.dataset.page = String(page);
    vi.spyOn(el, 'getBoundingClientRect').mockReturnValue(rect);
    return el;
}

function createArrowEvent() {
    return new KeyboardEvent('keydown', { key: 'ArrowRight', cancelable: true });
}

describe('usePdfCropSelection keyboard page targeting', () => {
    it('skips buffered pages and does not fall back to off-screen pages', () => {
        const container = document.createElement('div');
        vi.spyOn(container, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 500, 600));
        Object.defineProperties(container, {
            clientLeft: { configurable: true, value: 0 },
            clientTop: { configurable: true, value: 0 },
            clientWidth: { configurable: true, value: 500 },
            clientHeight: { configurable: true, value: 600 },
        });

        const bufferedPage = createPageEl(1, new DOMRect(50, 0, 400, 500), true);
        const visiblePage = createPageEl(2, new DOMRect(50, 200, 400, 300), false);
        container.append(bufferedPage, visiblePage);

        let crop!: ReturnType<typeof usePdfCropSelection>;
        const host = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    crop = usePdfCropSelection({
                        viewerContainer: ref<HTMLElement | null>(container),
                        viewRotation: ref(0),
                    });
                    return () => null;
                },
            }),
        );
        app.mount(host);
        try {
            crop.startCropSelection();
            expect(crop.handleKeyboardKey(createArrowEvent())).toBe(true);
            // Selection must sit inside page 2 (top >= 200), not the buffered page 1 (top === 0).
            expect(crop.selectionRect.value).not.toBeNull();
            expect(crop.selectionRect.value!.y).toBeGreaterThanOrEqual(200);

            // When only an off-screen page is mounted, keyboard crop must not target it.
            crop.cancelSelection();
            container.replaceChildren(createPageEl(3, new DOMRect(50, 1200, 400, 500), false));
            crop.startCropSelection();
            expect(crop.handleKeyboardKey(createArrowEvent())).toBe(true);
            expect(crop.selectionRect.value).toBeNull();
        } finally {
            app.unmount();
        }
    });
});
