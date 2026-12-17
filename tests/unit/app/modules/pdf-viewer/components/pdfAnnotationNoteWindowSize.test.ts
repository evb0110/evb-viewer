// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IAnnotationNotePosition } from '@app/types/annotationNoteWindow';
import type { IAnnotationNoteWindowBounds } from '@app/modules/pdf-viewer/engine/annotationNoteWindowBounds';
import PdfAnnotationNoteWindow from '@app/modules/pdf-viewer/components/annotations/PdfAnnotationNoteWindow.vue';
import { cast } from '@tests/helpers/cast';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: { value: 'en' },
    }),
}));

function bounds(width: number, height: number): IAnnotationNoteWindowBounds {
    return {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
        width,
        height,
    };
}

const unmounts: Array<() => void> = [];
afterEach(() => unmounts.splice(0).forEach((unmount) => unmount()));

/** Mounts a note window whose parent stores each reported position and passes it back, as the note store does. */
function mountNoteWindow(position: IAnnotationNotePosition) {
    const state = reactive({
        position,
        paneBounds: bounds(1000, 800),
    });
    const reported: IAnnotationNotePosition[] = [];
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(PdfAnnotationNoteWindow, {
                    annotationId: 'note-1',
                    pageNumber: requirePageNumber(1),
                    author: null,
                    createdAt: null,
                    modifiedAt: null,
                    text: 'Note',
                    position: state.position,
                    paneBounds: state.paneBounds,
                    pageRect: state.paneBounds,
                    'onUpdate:position': (next: IAnnotationNotePosition) => {
                        reported.push(next);
                        state.position = next;
                    },
                }),
        }),
    );
    app.component(
        'AppTooltip',
        defineComponent({
            inheritAttrs: false,
            setup:
                (_props, { slots }) =>
                () =>
                    slots.default?.(),
        }),
    );
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.mount(host);
    unmounts.push(() => {
        app.unmount();
        host.remove();
    });
    const element = host.querySelector<HTMLElement>('.note-window')!;
    return {
        element,
        state,
        reported,
        displayedSize: () => ({
            width: Number.parseFloat(element.style.width),
            height: Number.parseFloat(element.style.height),
        }),
    };
}

describe('PdfAnnotationNoteWindow size', () => {
    it('gives the note back the size the reader chose when a briefly short pane grows again', async () => {
        const note = mountNoteWindow({
            x: 100,
            y: 100,
            width: 420,
            height: 340,
        });
        await nextTick();
        expect(note.displayedSize()).toEqual({
            width: 420,
            height: 340,
        });

        note.state.paneBounds = bounds(300, 250);
        await nextTick();
        await nextTick();
        const clamped = note.displayedSize();
        expect(clamped.width).toBeLessThan(420);
        expect(clamped.height).toBeLessThan(340);
        // The clamp is a display of the pane, not a new size for the note.
        for (const position of note.reported) {
            expect(position).toMatchObject({
                width: 420,
                height: 340,
            });
        }

        note.state.paneBounds = bounds(1000, 800);
        await nextTick();
        await nextTick();
        expect(note.displayedSize()).toEqual({
            width: 420,
            height: 340,
        });
        expect(note.state.position).toMatchObject({
            width: 420,
            height: 340,
        });
    });

    it('keeps the other axis requested size when resizing only one axis in a clamped pane (UI-56)', async () => {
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
        try {
            const note = mountNoteWindow({
                x: 40,
                y: 40,
                width: 420,
                height: 360,
            });
            await nextTick();

            // Clamp only the height in a 300px-tall pane (displayed height becomes 284).
            note.state.paneBounds = bounds(1000, 300);
            await nextTick();
            await nextTick();
            expect(note.displayedSize()).toEqual({
                width: 420,
                height: 284,
            });

            // Resize ONLY width to 460 while height remains at the clamped 284.
            Object.defineProperties(note.element, {
                offsetWidth: { configurable: true, value: 460 },
                offsetHeight: { configurable: true, value: 284 },
            });
            const noteObservers = observers.filter((record) => record.targets.has(note.element));
            expect(noteObservers.length).toBeGreaterThan(0);
            const entry = cast<ResizeObserverEntry>({
                target: note.element,
                contentRect: new DOMRect(0, 0, 460, 284),
            });
            for (const record of noteObservers) {
                record.callback([entry], cast<ResizeObserver>(record));
            }
            await nextTick();
            expect(note.state.position).toMatchObject({
                width: 460,
                height: 360,
            });

            // When the pane grows back, the note keeps the new 460 width and restores the original 360 height.
            note.state.paneBounds = bounds(1000, 800);
            await nextTick();
            await nextTick();
            expect(note.displayedSize()).toEqual({
                width: 460,
                height: 360,
            });
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('exposes region accessibility attributes and supports touch pointer dragging', async () => {
        const note = mountNoteWindow({
            x: 100,
            y: 100,
            width: 300,
            height: 240,
        });
        await nextTick();

        expect(note.element.getAttribute('role')).toBe('region');
        expect(note.element.getAttribute('aria-label')).toBe('noteWindow.popUpNote');
        expect(note.element.querySelector('textarea')?.getAttribute('aria-label')).toBe('noteWindow.writeNote');

        const title = note.element.querySelector<HTMLElement>('.note-window__title')!;
        title.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                cancelable: true,
                button: 0,
                pointerId: 7,
                pointerType: 'touch',
                isPrimary: true,
                clientX: 120,
                clientY: 110,
            }),
        );
        await nextTick();
        window.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                pointerId: 7,
                pointerType: 'touch',
                clientX: 170,
                clientY: 150,
            }),
        );
        window.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                pointerId: 7,
                pointerType: 'touch',
                clientX: 170,
                clientY: 150,
            }),
        );
        await nextTick();

        expect(note.state.position).toMatchObject({
            x: 150,
            y: 140,
        });
    });
});
