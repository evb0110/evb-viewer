// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import { ToastProvider, ToastViewport } from 'reka-ui';

const resizeCallbacks = new Set<ResizeObserverCallback>();

class FakeResizeObserver implements ResizeObserver {
    private readonly callback: ResizeObserverCallback;

    constructor(callback: ResizeObserverCallback) {
        this.callback = callback;
    }

    observe() {
        resizeCallbacks.add(this.callback);
    }

    unobserve() {}

    disconnect() {
        resizeCallbacks.delete(this.callback);
    }
}

describe('AppToast height measurement', () => {
    let cleanup: (() => void) | null = null;
    const originalResizeObserver = globalThis.ResizeObserver;

    beforeEach(() => {
        resizeCallbacks.clear();
        vi.stubGlobal('ResizeObserver', FakeResizeObserver);
        vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
    });

    afterEach(() => {
        cleanup?.();
        cleanup = null;
        vi.unstubAllGlobals();
        globalThis.ResizeObserver = originalResizeObserver;
    });

    it('updates exposed height when the toast element resizes after mount', async () => {
        const { default: AppToast } = await import('@app/components/ui/AppToast.vue');
        let currentHeight = 48;
        const toastRef = ref<{ height: number } | null>(null);
        const host = document.createElement('div');
        document.body.append(host);

        const app = createApp(
            defineComponent({
                setup: () => () =>
                    h(ToastProvider, null, {
                        default: () => [
                            h(ToastViewport),
                            h(AppToast, {
                                ref: toastRef,
                                title: 'Notice',
                                description: 'Initial text',
                            }),
                        ],
                    }),
            }),
        );
        app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
        app.component('AppButton', defineComponent({ setup: () => () => h('button') }));
        app.mount(host);
        cleanup = () => {
            app.unmount();
            host.remove();
        };

        await nextTick();
        const rootEl = document.body.querySelector<HTMLElement>('[data-slot="root"]');
        expect(rootEl).not.toBeNull();
        vi.spyOn(rootEl!, 'getBoundingClientRect').mockImplementation(() => ({ height: currentHeight }) as DOMRect);

        for (const cb of resizeCallbacks) {
            cb([], {} as ResizeObserver);
        }
        await nextTick();
        expect(toastRef.value?.height).toBe(48);

        currentHeight = 112;
        for (const cb of resizeCallbacks) {
            cb([], {} as ResizeObserver);
        }
        await nextTick();
        expect(toastRef.value?.height).toBe(112);
    });
});
