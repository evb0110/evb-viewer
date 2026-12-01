// @vitest-environment happy-dom

import {afterEach, describe, expect, it} from 'vitest';
import {createApp, defineComponent, h, ref} from 'vue';
import {useResizablePanelWidth, type IResizablePanelBounds, type TResizablePanelEdge} from '@app/composables/useResizablePanelWidth';

const BOUNDS: IResizablePanelBounds = {
    minWidth: 240,
    maxWidth: 480,
    minNeighborWidth: 552,
};

let unmountHost: (() => void) | null = null;

function mountPanelWidth(edge: TResizablePanelEdge, preferredWidth = 320) {
    const width = ref(preferredWidth);
    let api: ReturnType<typeof useResizablePanelWidth> | null = null;
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => {
                api = useResizablePanelWidth({width, bounds: BOUNDS, edge});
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
    return {api: api!, width};
}

function pointerEvent(type: string, clientX: number) {
    return new PointerEvent(type, {clientX});
}

function drag(api: ReturnType<typeof useResizablePanelWidth>, fromX: number, toX: number) {
    api.startDrag(pointerEvent('pointerdown', fromX));
    window.dispatchEvent(pointerEvent('pointerup', toX));
}

afterEach(() => {
    unmountHost?.();
});

describe('useResizablePanelWidth', () => {
    it('widens a panel docked at the end when its start sash moves left, and narrows it moving right', () => {
        const {api, width} = mountPanelWidth('start');

        drag(api, 1000, 940);
        expect(api.presentedWidth.value).toBe(380);
        expect(width.value).toBe(380);

        drag(api, 940, 1072);
        expect(api.presentedWidth.value).toBe(248);
        expect(width.value).toBe(248);
    });

    it('widens a panel docked at the start when its end sash moves right', () => {
        const {api} = mountPanelWidth('end');

        drag(api, 320, 400);

        expect(api.presentedWidth.value).toBe(400);
    });

    it('stops a drag at the minimum and at the width the neighbouring content leaves', () => {
        const {api, width} = mountPanelWidth('start');
        api.setContainerWidth(900);
        expect(api.effectiveMaxWidth.value).toBe(900 - BOUNDS.minNeighborWidth);

        drag(api, 1000, 0);
        expect(api.presentedWidth.value).toBe(348);
        expect(width.value).toBe(348);

        drag(api, 1000, 2000);
        expect(api.presentedWidth.value).toBe(BOUNDS.minWidth);
    });

    it('presents a narrow container within its limit without rewriting the preference', () => {
        const {api, width} = mountPanelWidth('start', 460);

        api.setContainerWidth(800);
        expect(api.presentedWidth.value).toBe(800 - BOUNDS.minNeighborWidth);
        // A hidden tab measures zero; the last real width stays in force.
        api.setContainerWidth(0);
        expect(api.presentedWidth.value).toBe(800 - BOUNDS.minNeighborWidth);
        api.setContainerWidth(1400);

        expect(width.value).toBe(460);
        expect(api.presentedWidth.value).toBe(460);
    });

    it('steps from the keyboard within the drag bounds and reaches both bounds', () => {
        const {api, width} = mountPanelWidth('start');
        api.setContainerWidth(1440);

        api.resizeBy(16);
        expect(width.value).toBe(336);
        api.resizeBy(Number.POSITIVE_INFINITY);
        expect(width.value).toBe(BOUNDS.maxWidth);
        api.resizeBy(Number.NEGATIVE_INFINITY);
        expect(width.value).toBe(BOUNDS.minWidth);
    });

    it('stores whole pixels when the pointer lands between them', () => {
        const {api, width} = mountPanelWidth('start');

        drag(api, 1000.5, 972);

        expect(width.value).toBe(349);
    });

    it('ignores pointermove and pointerup from a second pointer during an active drag', () => {
        const {api, width} = mountPanelWidth('start');

        api.startDrag(new PointerEvent('pointerdown', {clientX: 1000, pointerId: 1}));
        expect(api.isDragging.value).toBe(true);

        window.dispatchEvent(new PointerEvent('pointermove', {clientX: 600, pointerId: 2}));
        window.dispatchEvent(new PointerEvent('pointerup', {clientX: 600, pointerId: 2}));
        expect(api.isDragging.value).toBe(true);
        expect(width.value).toBe(320);

        window.dispatchEvent(new PointerEvent('pointerup', {clientX: 960, pointerId: 1}));
        expect(api.isDragging.value).toBe(false);
        expect(width.value).toBe(360);
    });

    it('preserves stored preference when the container grows during a drag without pointer movement', () => {
        const {api, width} = mountPanelWidth('start', 460);
        api.setContainerWidth(852);
        expect(api.presentedWidth.value).toBe(300);

        api.startDrag(new PointerEvent('pointerdown', {clientX: 500, pointerId: 1}));
        api.setContainerWidth(1200);
        expect(api.presentedWidth.value).toBe(460);

        window.dispatchEvent(new PointerEvent('pointerup', {clientX: 500, pointerId: 1}));
        expect(width.value).toBe(460);
        expect(api.presentedWidth.value).toBe(460);
    });
});
