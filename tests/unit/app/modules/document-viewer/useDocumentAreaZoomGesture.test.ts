// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, shallowRef } from 'vue';
import type { IClientRect } from '@app/modules/document-viewer/regionGeometry';

vi.mock('@app/utils/clientPlatform', () => ({ isMacClientPlatform: () => true }));

const { useDocumentAreaZoomGesture } = await import('@app/modules/document-viewer/input/useDocumentAreaZoomGesture');

type TGesture = ReturnType<typeof useDocumentAreaZoomGesture>;

function pointer(type: string, init: PointerEventInit) {
    return new PointerEvent(type, { bubbles: true, cancelable: true, pointerId: 1, pointerType: 'mouse', button: 0, ...init });
}

function mountGesture(zoomToArea: (area: IClientRect) => boolean) {
    const mountTarget = document.createElement('div');
    document.body.append(mountTarget);
    const root = shallowRef<HTMLElement | null>(null);
    const viewport = shallowRef<HTMLElement | null>(null);
    const observeInteraction = vi.fn();
    let gesture: TGesture | null = null;
    const app = createApp(
        defineComponent({
            setup() {
                gesture = useDocumentAreaZoomGesture({ root, viewport, zoomToArea, observeInteraction });
                return () =>
                    h('div', { ref: (element) => (root.value = element instanceof HTMLElement ? element : null) }, [
                        h('div', { ref: (element) => (viewport.value = element instanceof HTMLElement ? element : null) }, [
                            h('span', { class: 'text' }),
                        ]),
                    ]);
            },
        }),
    );
    app.mount(mountTarget);
    const viewportElement = viewport.value!;
    viewportElement.getBoundingClientRect = () => new DOMRect(0, 0, 800, 600);
    Object.defineProperty(viewportElement, 'clientWidth', { value: 785 });
    Object.defineProperty(viewportElement, 'clientHeight', { value: 600 });
    root.value!.getBoundingClientRect = () => new DOMRect(0, 0, 800, 600);
    root.value!.setPointerCapture = vi.fn();
    root.value!.hasPointerCapture = () => false;
    return {
        gesture: gesture!,
        observeInteraction,
        text: mountTarget.querySelector<HTMLElement>('.text')!,
        unmount: () => {
            app.unmount();
            mountTarget.remove();
        },
    };
}

describe('document area zoom gesture', () => {
    let cleanup: (() => void) | null = null;
    afterEach(() => {
        cleanup?.();
        cleanup = null;
    });

    it('turns a Command-drag into one zoom of the dragged area and swallows its click', async () => {
        const zoomToArea = vi.fn(() => true);
        const mounted = mountGesture(zoomToArea);
        cleanup = mounted.unmount;
        const textPress = vi.fn();
        const textClick = vi.fn();
        mounted.text.addEventListener('pointerdown', textPress);
        mounted.text.addEventListener('click', textClick);

        const down = pointer('pointerdown', { clientX: 100, clientY: 120, metaKey: true });
        mounted.text.dispatchEvent(down);
        expect(down.defaultPrevented).toBe(true);
        expect(textPress).not.toHaveBeenCalled();

        mounted.text.dispatchEvent(pointer('pointermove', { clientX: 300, clientY: 220, metaKey: true }));
        await nextTick();
        expect(mounted.gesture.selectionRect.value).toEqual({ x: 100, y: 120, width: 200, height: 100 });

        // Released past the scrollbar: the area stops at the viewport's client box.
        mounted.text.dispatchEvent(pointer('pointerup', { clientX: 900, clientY: 240 }));
        mounted.text.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));

        expect(mounted.observeInteraction).toHaveBeenCalledOnce();
        expect(zoomToArea).toHaveBeenCalledWith({ left: 100, top: 120, right: 785, bottom: 240 });
        expect(textClick).not.toHaveBeenCalled();
        expect(mounted.gesture.selectionRect.value).toBeNull();
    });

    it('leaves plain presses and modifier clicks to the document', () => {
        const zoomToArea = vi.fn(() => true);
        const mounted = mountGesture(zoomToArea);
        cleanup = mounted.unmount;
        const textClick = vi.fn();
        mounted.text.addEventListener('click', textClick);

        const plain = pointer('pointerdown', { clientX: 100, clientY: 100 });
        mounted.text.dispatchEvent(plain);
        expect(plain.defaultPrevented).toBe(false);

        mounted.text.dispatchEvent(pointer('pointerdown', { clientX: 100, clientY: 100, metaKey: true }));
        mounted.text.dispatchEvent(pointer('pointerup', { clientX: 103, clientY: 102, metaKey: true }));
        mounted.text.dispatchEvent(new MouseEvent('click', { bubbles: true }));

        expect(zoomToArea).not.toHaveBeenCalled();
        expect(textClick).toHaveBeenCalledOnce();
    });

    it('arms one drag without a modifier, and Escape disarms it', async () => {
        const zoomToArea = vi.fn(() => true);
        const mounted = mountGesture(zoomToArea);
        cleanup = mounted.unmount;

        mounted.gesture.toggle();
        expect(mounted.gesture.armed.value).toBe(true);
        await nextTick();
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
        expect(mounted.gesture.armed.value).toBe(false);

        mounted.gesture.toggle();
        mounted.text.dispatchEvent(pointer('pointerdown', { clientX: 400, clientY: 300 }));
        mounted.text.dispatchEvent(pointer('pointerup', { clientX: 500, clientY: 360 }));
        expect(zoomToArea).toHaveBeenCalledWith({ left: 400, top: 300, right: 500, bottom: 360 });
        expect(mounted.gesture.armed.value).toBe(false);

        // A finger drag pans, unless the area zoom is armed.
        const pan = pointer('pointerdown', { clientX: 400, clientY: 300, pointerType: 'touch', metaKey: true });
        mounted.text.dispatchEvent(pan);
        expect(pan.defaultPrevented).toBe(false);
        mounted.text.dispatchEvent(pointer('pointercancel', { pointerType: 'touch' }));
        mounted.gesture.toggle();
        mounted.text.dispatchEvent(pointer('pointerdown', { clientX: 200, clientY: 100, pointerType: 'touch', pointerId: 2 }));
        mounted.text.dispatchEvent(pointer('pointerup', { clientX: 280, clientY: 160, pointerType: 'touch', pointerId: 2 }));
        expect(zoomToArea).toHaveBeenLastCalledWith({ left: 200, top: 100, right: 280, bottom: 160 });

        // Disarmed again: the next plain drag is the document's.
        const next = pointer('pointerdown', { clientX: 400, clientY: 300 });
        mounted.text.dispatchEvent(next);
        expect(next.defaultPrevented).toBe(false);
    });
});
