// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, ref } from 'vue';

const mocks = vi.hoisted(() => ({ useEventListener: vi.fn() }));

vi.mock('@vueuse/core', () => ({ useEventListener: mocks.useEventListener }));

function rect(left: number, top: number, width: number, height: number): DOMRect {
    return {
        x: left,
        y: top,
        left,
        top,
        width,
        height,
        right: left + width,
        bottom: top + height,
        toJSON: () => ({}),
    };
}

function pointerEvent(init: Partial<PointerEvent> & { currentTarget?: EventTarget | null }): PointerEvent {
    return init as PointerEvent;
}

describe('useTabDragReorder', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        document.body.innerHTML = '';
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('keeps same-pane reorder and click suppression working with the fixed preview', async () => {
        vi.useFakeTimers({ toFake: ['Date'] });
        const handlers = new Map<string, (event: PointerEvent) => void>();
        mocks.useEventListener.mockImplementation((_target, event, handler) => {
            handlers.set(String(event), handler as (event: PointerEvent) => void);
            return vi.fn();
        });

        const container = document.createElement('div');
        container.getBoundingClientRect = vi.fn(() => rect(100, 10, 200, 32));

        const firstTab = document.createElement('button');
        firstTab.dataset.tabId = 'tab-1';
        firstTab.textContent = 'Document tab';
        firstTab.getBoundingClientRect = vi.fn(() => rect(100, 10, 80, 32));
        firstTab.setPointerCapture = vi.fn();

        const secondTab = document.createElement('button');
        secondTab.dataset.tabId = 'tab-2';
        secondTab.textContent = 'Other tab';
        secondTab.getBoundingClientRect = vi.fn(() => rect(180, 10, 80, 32));

        container.append(firstTab, secondTab);
        document.body.append(container);

        const onReorder = vi.fn();
        const onDrop = vi.fn();
        const { useTabDragReorder } = await import('@app/modules/workspace-shell/composables/useTabDragReorder');
        let drag!: ReturnType<typeof useTabDragReorder>;
        const appHost = document.createElement('div');
        document.body.append(appHost);
        const app = createApp({
            setup() {
                drag = useTabDragReorder(ref(container), onReorder, undefined, onDrop);
                return () => null;
            },
        });
        app.mount(appHost);

        drag.onPointerDown(
            pointerEvent({
                button: 0,
                clientX: 120,
                clientY: 20,
                currentTarget: firstTab,
                pointerId: 1,
            }),
            0,
        );

        handlers.get('pointermove')?.(pointerEvent({ clientX: 230, clientY: 20 }));

        expect(secondTab.style.transform).toBe('translateX(-80px)');

        handlers.get('pointerup')?.(pointerEvent({ clientX: 230, clientY: 20 }));

        expect(onReorder).toHaveBeenCalledWith(0, 1);
        expect(onDrop).not.toHaveBeenCalled();
        expect(secondTab.style.transform).toBe('');
        expect(document.body.querySelector('[data-tab-drag-preview="true"]')).toBeNull();
        expect(drag.shouldSuppressClick()).toBe(true);
        const dragEndedAt = Date.now();
        vi.setSystemTime(dragEndedAt + 299);
        expect(drag.shouldSuppressClick()).toBe(true);
        vi.setSystemTime(dragEndedAt + 300);
        expect(drag.shouldSuppressClick()).toBe(false);
        app.unmount();
    });

    it('ignores touch pointerdown so horizontal swipes scroll the tab strip on mobile', async () => {
        const container = document.createElement('div');
        const firstTab = document.createElement('button');
        firstTab.dataset.tabId = 'tab-1';
        firstTab.setPointerCapture = vi.fn();
        container.append(firstTab);
        document.body.append(container);

        const onReorder = vi.fn();
        const { useTabDragReorder } = await import('@app/modules/workspace-shell/composables/useTabDragReorder');
        let drag!: ReturnType<typeof useTabDragReorder>;
        const appHost = document.createElement('div');
        document.body.append(appHost);
        const app = createApp({
            setup() {
                drag = useTabDragReorder(ref(container), onReorder);
                return () => null;
            },
        });
        app.mount(appHost);

        drag.onPointerDown(
            pointerEvent({
                button: 0,
                pointerType: 'touch',
                clientX: 120,
                clientY: 20,
                currentTarget: firstTab,
                pointerId: 1,
            }),
            0,
        );

        expect(firstTab.setPointerCapture).not.toHaveBeenCalled();
        expect(drag.isDragging.value).toBe(false);
        app.unmount();
    });
});
