// @vitest-environment happy-dom

import { createApp, h, nextTick, ref } from 'vue';
import { expect, it, onTestFinished, vi } from 'vitest';
import EditorPanesGrid from '@app/modules/workspace-shell/components/EditorPanesGrid.vue';
import { requirePaneId, type IEditorLayoutSplitNode } from '@contracts/editorPanes';

it.each([
    { orientation: 'horizontal', direction: 'ltr', delta: 99.4 },
    { orientation: 'horizontal', direction: 'rtl', delta: -99.4 },
    { orientation: 'vertical', direction: 'ltr', delta: 99.4 },
] as const)(
    'keeps a stationary $orientation $direction sash and uses the pane space for a drag',
    async ({ orientation, direction, delta }) => {
        const ratios: number[] = [];
        const node: IEditorLayoutSplitNode = {
            type: 'split',
            id: 'split',
            orientation,
            ratio: 0.5,
            first: { type: 'leaf', paneId: requirePaneId('one') },
            second: { type: 'leaf', paneId: requirePaneId('two') },
        };
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp({
            render: () =>
                h(EditorPanesGrid, {
                    node,
                    soloMode: false,
                    soloPaneId: null,
                    onUpdateSplitRatio: (_id: string, ratio: number) => ratios.push(ratio),
                }),
        });
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });

        const container = host.querySelector<HTMLElement>('.editor-split')!;
        const sash = host.querySelector<HTMLElement>('[role="separator"]')!;
        container.style.direction = direction;
        vi.spyOn(container, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 1000, 1000));
        vi.spyOn(sash, 'getBoundingClientRect').mockReturnValue(
            orientation === 'horizontal' ? new DOMRect(497, 0, 6, 1000) : new DOMRect(0, 497, 1000, 6),
        );
        sash.setPointerCapture = vi.fn();

        function dispatch(target: EventTarget, type: string, position: number) {
            target.dispatchEvent(new PointerEvent(type, { clientX: position, clientY: position, pointerId: 1, bubbles: true }));
        }

        dispatch(sash, 'pointerdown', 502);
        await nextTick();
        dispatch(window, 'pointerup', 502);
        expect(ratios).toEqual([]);

        dispatch(sash, 'pointerdown', 502);
        await nextTick();
        dispatch(window, 'pointerup', 502 + delta);
        expect(ratios).toHaveLength(1);
        expect(ratios[0]).toBeCloseTo(0.6);
    },
);

it('shows only the solo pane, without a sash, and lays every pane out again after', async () => {
    const node: IEditorLayoutSplitNode = {
        type: 'split',
        id: 'split',
        orientation: 'horizontal',
        ratio: 0.5,
        first: { type: 'leaf', paneId: requirePaneId('one') },
        second: { type: 'leaf', paneId: requirePaneId('two') },
    };
    const solo = ref<string | null>('two');
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp({
        render: () =>
            h(EditorPanesGrid, {
                node,
                soloMode: solo.value !== null,
                soloPaneId: solo.value,
            }),
    });
    app.mount(host);
    onTestFinished(() => {
        app.unmount();
        host.remove();
    });
    const slots = () => [...host.querySelectorAll<HTMLElement>('[data-editor-pane-slot]')].map((slot) => slot.dataset.editorPaneSlot);

    expect(slots()).toEqual(['two']);
    expect(host.querySelector('[role="separator"]')).toBeNull();

    solo.value = null;
    await nextTick();
    expect(slots()).toEqual(['one', 'two']);
    expect(host.querySelector('[role="separator"]')).not.toBeNull();
});
