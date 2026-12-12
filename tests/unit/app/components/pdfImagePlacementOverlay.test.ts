// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, createApp, defineComponent, h, nextTick, ref } from 'vue';
import type { IPdfImagePlacementDraft, IPdfImagePlacementRectUpdate } from '@app/types/pdfImagePlacement';
import PdfImagePlacementOverlay from '@app/modules/pdf-viewer/components/PdfImagePlacementOverlay.vue';
import {
    annotationEditorSurfaceKey,
    type IAnnotationEditorSurface,
} from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { cast } from '@tests/helpers/cast';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

const placement: IPdfImagePlacementDraft = {
    stableKey: 'placed-image-draft',
    viewRotation: 0,
    pageNumber: 1,
    x: 0.2,
    y: 0.25,
    width: 0.3,
    height: 0.2,
    rotationDegrees: 15,
    previewUrl: 'blob:image-placement-preview',
    fileName: 'stamp.jpg',
    mimeType: 'image/jpeg',
    sourcePixelWidth: 300,
    sourcePixelHeight: 200,
    bytes: new Uint8Array([1, 2, 3]),
};

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

function mountOverlay(busy = false, echoRectangleUpdates = false, active?: boolean, parent: HTMLElement = document.body) {
    const host = document.createElement('div');
    parent.append(host);
    const currentPlacement = ref(placement);
    const updates: IPdfImagePlacementRectUpdate[] = [];
    const events = {
        cancel: 0,
        finalize: 0,
    };
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(PdfImagePlacementOverlay, {
                    placement: currentPlacement.value,
                    busy,
                    onUpdateRect: (update: IPdfImagePlacementRectUpdate) => {
                        updates.push(update);
                        if (echoRectangleUpdates) {
                            currentPlacement.value = {
                                ...currentPlacement.value,
                                ...update,
                            };
                        }
                    },
                    onCancel: () => {
                        events.cancel += 1;
                    },
                    onFinalize: () => {
                        events.finalize += 1;
                    },
                }),
        }),
    );
    if (active !== undefined) {
        app.provide(annotationEditorSurfaceKey, cast<IAnnotationEditorSurface>({ isActive: computed(() => active) }));
    }
    app.mount(host);

    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    return {
        events,
        host,
        updates,
        currentPlacement,
        unmount,
    };
}

const gestureHandles = [
    ['move', '.pdf-image-placement__surface'],
    ['resize', '.pdf-image-placement__resizer--se'],
    ['rotate', '.pdf-image-placement__rotate-handle'],
] as const;

async function completeImageGesture(selector: string, ending: 'pointerup' | 'lostpointercapture' | 'pointercancel', buttons = 0) {
    const overlay = mountOverlay(false, true);
    const frame = overlay.host.querySelector<HTMLElement>('.pdf-image-placement')!;
    vi.spyOn(frame.parentElement!, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 600, 800));
    const handle = overlay.host.querySelector<HTMLElement>(selector)!;
    handle.setPointerCapture = vi.fn();
    handle.hasPointerCapture = vi.fn(() => false);
    handle.dispatchEvent(
        new PointerEvent('pointerdown', {
            pointerId: 1,
            pointerType: 'mouse',
            button: 0,
            buttons: 1,
            clientX: 200,
            clientY: 300,
            bubbles: true,
        }),
    );
    await nextTick();
    window.dispatchEvent(
        new PointerEvent('pointermove', {
            pointerId: 1,
            pointerType: 'mouse',
            button: -1,
            buttons: 1,
            clientX: 225,
            clientY: 325,
        }),
    );
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    await nextTick();
    const preview = overlay.updates.at(-1);
    expect(preview).toBeDefined();

    // Leave a move queued when capture disappears. Completion must consume the
    // release coordinates, and cancellation must discard the queued update.
    const releasePoint = {
        pointerId: 1,
        pointerType: 'mouse',
        clientX: 260,
        clientY: 350,
    };
    window.dispatchEvent(
        new PointerEvent('pointermove', {
            ...releasePoint,
            button: -1,
            buttons: 1,
        }),
    );
    window.dispatchEvent(
        new PointerEvent(ending, {
            ...releasePoint,
            button: ending === 'pointerup' ? 0 : -1,
            buttons,
        }),
    );
    await nextTick();
    const final = overlay.updates.at(-1);
    const updateCount = overlay.updates.length;
    window.dispatchEvent(
        new PointerEvent('pointermove', {
            ...releasePoint,
            button: -1,
            buttons: 0,
        }),
    );
    window.dispatchEvent(
        new PointerEvent('pointerup', {
            ...releasePoint,
            button: 0,
            buttons: 0,
        }),
    );
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    await nextTick();
    expect(overlay.updates).toHaveLength(updateCount);
    expect(document.documentElement.hasAttribute('data-pdf-image-placement-cursor')).toBe(false);
    expect(overlay.events).toEqual({
        cancel: 0,
        finalize: 0,
    });
    overlay.unmount();
    return {
        preview,
        final,
    };
}

describe('PdfImagePlacementOverlay', () => {
    it.each(gestureHandles)('finishes %s at released-mouse capture loss before pointerup', async (_mode, selector) => {
        const normal = await completeImageGesture(selector, 'pointerup');
        const lostCapture = await completeImageGesture(selector, 'lostpointercapture');
        expect(normal.final).not.toEqual(normal.preview);
        expect(lostCapture.final).toEqual(normal.final);
    });

    it.each(gestureHandles)('rolls back %s on genuine cancellation or capture loss while held', async (_mode, selector) => {
        for (const ending of ['pointercancel', 'lostpointercapture'] as const) {
            const result = await completeImageGesture(selector, ending, ending === 'pointercancel' ? 0 : 1);
            expect(result.final).not.toEqual(result.preview);
            expect(result.final).toEqual({
                x: placement.x,
                y: placement.y,
                width: placement.width,
                height: placement.height,
                rotationDegrees: placement.rotationDegrees,
            });
        }
    });

    it('continues a drag when the parent echoes each rectangle update through props', async () => {
        const { host, updates, currentPlacement } = mountOverlay(false, true);
        const frame = host.querySelector<HTMLElement>('.pdf-image-placement')!;
        vi.spyOn(frame.parentElement!, 'getBoundingClientRect').mockReturnValue({
            left: 0,
            top: 0,
            width: 600,
            height: 800,
        } as DOMRect);
        const handle = host.querySelector<HTMLElement>('.pdf-image-placement__surface')!;
        handle.setPointerCapture = vi.fn();
        handle.hasPointerCapture = vi.fn(() => false);
        handle.dispatchEvent(
            new PointerEvent('pointerdown', {
                pointerId: 1,
                button: 0,
                clientX: 200,
                clientY: 300,
                bubbles: true,
            }),
        );
        await nextTick();
        for (let step = 1; step <= 8; step += 1) {
            window.dispatchEvent(
                new PointerEvent('pointermove', {
                    pointerId: 1,
                    clientX: 200 + step * 6,
                    clientY: 300 + step * 4,
                }),
            );
            await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
            await nextTick();
        }
        window.dispatchEvent(
            new PointerEvent('pointerup', {
                pointerId: 1,
                clientX: 248,
                clientY: 332,
            }),
        );
        await nextTick();
        expect(updates.length).toBeGreaterThanOrEqual(8);
        expect(currentPlacement.value.x).toBeCloseTo(placement.x + 48 / 600);
        expect(currentPlacement.value.y).toBeCloseTo(placement.y + 32 / 800);
    });

    describe('Apply to Page bar', () => {
        function stubRect(element: Element, left: number, top: number, width: number, height: number) {
            vi.spyOn(element, 'getBoundingClientRect').mockReturnValue(new DOMRect(left, top, width, height));
        }

        // A small image at the bottom-right corner of a page in Fit Width: the
        // bar below it would leave the pane, which clips it at the edge.
        it('stays inside the visible viewer at the page corner, above the image', async () => {
            const viewer = document.createElement('div');
            viewer.className = 'pdfViewer';
            document.body.append(viewer);
            try {
                Object.defineProperties(viewer, {
                    clientWidth: { value: 800 },
                    clientHeight: { value: 600 },
                });
                stubRect(viewer, 0, 0, 815, 600);
                const { host } = mountOverlay(false, false, undefined, viewer);
                await nextTick();
                const frame = host.querySelector<HTMLElement>('.pdf-image-placement')!;
                // The theme's 0.6rem gap, resolved here because this DOM loads no stylesheet.
                frame.style.setProperty('--app-pdf-image-placement-controls-offset', '10px');
                stubRect(frame, 700, 520, 80, 60);
                stubRect(host.querySelector('.pdf-image-placement__transform')!, 700, 520, 80, 60);
                stubRect(host.querySelector('.pdf-image-placement__rotate-handle')!, 731, 473, 18, 18);
                const controls = host.querySelector<HTMLElement>('.pdf-image-placement__controls')!;
                Object.defineProperties(controls, {
                    offsetWidth: { value: 220 },
                    offsetHeight: { value: 34 },
                });

                viewer.dispatchEvent(new Event('scroll'));
                await nextTick();

                expect(controls.dataset.side).toBe('above');
                const left = 700 + Number.parseFloat(controls.style.left);
                const top = 520 + Number.parseFloat(controls.style.top);
                expect(left).toBeGreaterThanOrEqual(10);
                expect(left + 220).toBeLessThanOrEqual(790);
                expect(top).toBeGreaterThanOrEqual(10);
                expect(top + 34).toBeLessThanOrEqual(473 - 10);
            } finally {
                viewer.remove();
            }
        });
    });

    describe('keyboard', () => {
        const press = (target: EventTarget, key: string) =>
            target.dispatchEvent(
                new KeyboardEvent('keydown', {
                    key,
                    bubbles: true,
                    cancelable: true,
                }),
            );

        it('embeds with Enter and cancels with Escape on the image', () => {
            const overlay = mountOverlay();
            press(overlay.host.querySelector('.pdf-image-placement__surface')!, 'Enter');
            expect(overlay.events).toEqual({
                cancel: 0,
                finalize: 1,
            });
            press(overlay.host.querySelector('.pdf-image-placement__surface')!, 'Escape');
            expect(overlay.events.cancel).toBe(1);
        });

        it('leaves Enter on an outside summary to its native control', () => {
            const overlay = mountOverlay(false, false, true);
            const details = document.createElement('details');
            details.innerHTML = '<summary>Thinking</summary><p>Thought</p>';
            document.body.append(details);
            try {
                const summary = details.querySelector('summary')!;
                summary.focus();
                expect(press(summary, 'Enter')).toBe(true);
                expect(overlay.events).toEqual({
                    cancel: 0,
                    finalize: 0,
                });
            } finally {
                details.remove();
            }
        });

        it('takes Enter only in the active pane', () => {
            const inactive = mountOverlay(false, false, false);
            const active = mountOverlay(false, false, true);
            press(document.body, 'Enter');
            expect(active.events.finalize).toBe(1);
            expect(inactive.events.finalize, 'the other pane keeps its placement').toBe(0);
        });
    });

    it('repositions the Apply bar when page zoom resizes the placement frame without changing viewer size or scroll (UI-20)', async () => {
        const observers: Array<{ callback: ResizeObserverCallback; targets: Set<Element> }> = [];
        class FakeResizeObserver {
            private readonly record: { callback: ResizeObserverCallback; targets: Set<Element> };
            constructor(callback: ResizeObserverCallback) {
                this.record = { callback, targets: new Set() };
                observers.push(this.record);
            }
            observe(target: Element) {
                this.record.targets.add(target);
            }
            unobserve(target: Element) {
                this.record.targets.delete(target);
            }
            disconnect() {
                this.record.targets.clear();
            }
        }
        vi.stubGlobal('ResizeObserver', FakeResizeObserver);

        const viewer = document.createElement('div');
        viewer.className = 'pdfViewer';
        document.body.append(viewer);
        try {
            let frameRect = new DOMRect(120, 120, 180, 140);
            const viewerRect = new DOMRect(0, 0, 500, 400);
            vi.spyOn(viewer, 'getBoundingClientRect').mockReturnValue(viewerRect);
            Object.defineProperties(viewer, {
                clientLeft: { configurable: true, value: 0 },
                clientTop: { configurable: true, value: 0 },
                clientWidth: { configurable: true, value: 500 },
                clientHeight: { configurable: true, value: 400 },
            });

            const overlay = mountOverlay(false, false, true, viewer);
            const frame = overlay.host.querySelector<HTMLElement>('.pdf-image-placement')!;
            const transform = overlay.host.querySelector<HTMLElement>('.pdf-image-placement__transform')!;
            const rotateHandle = overlay.host.querySelector<HTMLElement>('.pdf-image-placement__rotate-handle')!;
            const controls = overlay.host.querySelector<HTMLElement>('.pdf-image-placement__controls')!;

            vi.spyOn(frame, 'getBoundingClientRect').mockImplementation(() => frameRect);
            vi.spyOn(transform, 'getBoundingClientRect').mockImplementation(() => frameRect);
            vi.spyOn(rotateHandle, 'getBoundingClientRect').mockImplementation(
                () => new DOMRect(frameRect.left + frameRect.width / 2 - 8, frameRect.top - 24, 16, 16),
            );
            Object.defineProperties(controls, {
                offsetWidth: { configurable: true, value: 160 },
                offsetHeight: { configurable: true, value: 36 },
            });

            await nextTick();
            expect(controls.dataset.side).toBe('below');

            // Zooming the page pushes the frame near the bottom of the unchanged scroll viewport
            // without changing viewer dimensions or scroll offsets.
            frameRect = new DOMRect(120, 240, 260, 150);
            const frameObservers = observers.filter((record) => record.targets.has(frame) || record.targets.has(overlay.host));
            expect(frameObservers.length).toBeGreaterThan(0);
            for (const record of frameObservers) {
                record.callback([], cast<ResizeObserver>(record));
            }
            await nextTick();

            expect(controls.dataset.side).toBe('above');
        } finally {
            viewer.remove();
            vi.unstubAllGlobals();
        }
    });
});
