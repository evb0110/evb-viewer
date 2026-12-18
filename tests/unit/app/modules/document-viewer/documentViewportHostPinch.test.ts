// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h } from 'vue';
import DocumentViewportHost from '@app/modules/document-viewer/runtime/DocumentViewportHost.vue';
import type { IDocumentWheelInteraction } from '@app/modules/document-viewer/input/documentWheelInteraction';

function createTouchEvent(type: string, touches: Array<{ clientX: number; clientY: number; target: EventTarget }>, cancelable = true) {
    const event = new Event(type, { bubbles: true, cancelable });
    const list = Object.assign([...touches], {
        item: (index: number) => touches[index] ?? null,
    });
    Object.defineProperty(event, 'touches', { value: list });
    Object.defineProperty(event, 'changedTouches', { value: list });
    return event as unknown as TouchEvent;
}

describe('DocumentViewportHost touch pinch', () => {
    it('emits pinch pan deltas on the zoom interaction instead of calling raw viewport.scrollBy', () => {
        const wheels: IDocumentWheelInteraction[] = [];
        let viewportEl: HTMLElement | null = null;
        const mountTarget = document.createElement('div');
        document.body.append(mountTarget);
        const app = createApp(
            defineComponent({
                setup() {
                    return () =>
                        h(
                            DocumentViewportHost,
                            {
                                openingPageShell: null,
                                openingPageVisual: 'fresh',
                                setOpeningPage: () => {},
                                setViewport: (element: HTMLElement | null) => {
                                    viewportEl = element;
                                },
                                onWheel: (interaction: IDocumentWheelInteraction) => {
                                    wheels.push(interaction);
                                },
                            },
                            {
                                default: () => h('div', { class: 'page-target' }),
                            },
                        );
                },
            }),
        );
        app.mount(mountTarget);
        try {
            expect(viewportEl).not.toBeNull();
            const scrollBy = vi.fn();
            Object.defineProperty(viewportEl!, 'scrollBy', {
                configurable: true,
                value: scrollBy,
            });
            const target = mountTarget.querySelector<HTMLElement>('.page-target');
            expect(target).not.toBeNull();

            target!.dispatchEvent(
                createTouchEvent('touchstart', [
                    { clientX: 100, clientY: 200, target: target! },
                    { clientX: 200, clientY: 200, target: target! },
                ]),
            );
            target!.dispatchEvent(
                createTouchEvent('touchmove', [
                    { clientX: 80, clientY: 210, target: target! },
                    { clientX: 260, clientY: 210, target: target! },
                ]),
            );

            expect(scrollBy).not.toHaveBeenCalled();
            expect(wheels).toHaveLength(1);
            expect(wheels[0]!.intent).toBe('zoom');
            expect(wheels[0]!.deltaPx).toBeLessThan(0);
            expect(wheels[0]!.pinch?.panBy).toEqual({
                x: -20,
                y: -10,
            });
            expect(wheels[0]!.event.clientX).toBe(170);
            expect(wheels[0]!.event.clientY).toBe(210);
            const signal = wheels[0]!.pinch!.signal;
            expect(signal.aborted).toBe(false);
            target!.dispatchEvent(createTouchEvent('touchend', [{ clientX: 80, clientY: 210, target: target! }]));
            expect(signal.aborted).toBe(true);
        } finally {
            app.unmount();
            mountTarget.remove();
        }
    });
});
