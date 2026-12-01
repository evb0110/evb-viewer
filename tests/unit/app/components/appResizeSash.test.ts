// @vitest-environment happy-dom

import {afterEach, describe, expect, it} from 'vitest';
import {createApp, h} from 'vue';
import AppResizeSash from '@app/components/AppResizeSash.vue';
import {SIDEBAR} from '@app/constants/pdfLayout';
import type {TResizablePanelEdge} from '@app/composables/useResizablePanelWidth';

let unmountHost: (() => void) | null = null;

function mountSash(edge: TResizablePanelEdge) {
    const steps: number[] = [];
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp({
        render: () =>
            h(AppResizeSash, {
                edge,
                label: 'Resize sidebar',
                active: false,
                valueNow: 320.4,
                valueMin: 240,
                valueMax: 480,
                onResizeBy: (delta: number) => steps.push(delta),
            }),
    });
    app.mount(host);
    unmountHost = () => {
        app.unmount();
        host.remove();
        unmountHost = null;
    };
    const sash = host.querySelector<HTMLElement>('[role="separator"]')!;
    const press = (key: string, init: KeyboardEventInit = {}) => {
        const event = new KeyboardEvent('keydown', {key, cancelable: true, ...init});
        sash.dispatchEvent(event);
        return event.defaultPrevented;
    };
    return {sash, steps, press};
}

afterEach(() => {
    unmountHost?.();
});

describe('AppResizeSash', () => {
    it('announces a vertical separator with the panel width and its bounds', () => {
        const {sash} = mountSash('start');

        expect(sash.getAttribute('aria-orientation')).toBe('vertical');
        expect(sash.getAttribute('aria-label')).toBe('Resize sidebar');
        expect(sash.getAttribute('aria-valuenow')).toBe('320');
        expect(sash.getAttribute('aria-valuemin')).toBe('240');
        expect(sash.getAttribute('aria-valuemax')).toBe('480');
        expect(sash.tabIndex).toBe(0);
    });

    it('widens a panel docked at the end with the left arrow, which moves its sash outward', () => {
        const {press, steps} = mountSash('start');

        expect(press('ArrowLeft')).toBe(true);
        expect(press('ArrowRight')).toBe(true);
        press('Home');
        press('End');

        expect(steps).toEqual([SIDEBAR.KEYBOARD_STEP, -SIDEBAR.KEYBOARD_STEP, Number.NEGATIVE_INFINITY, Number.POSITIVE_INFINITY]);
    });

    it('widens a panel docked at the start with the right arrow', () => {
        const {press, steps} = mountSash('end');

        press('ArrowRight');
        press('ArrowLeft');

        expect(steps).toEqual([SIDEBAR.KEYBOARD_STEP, -SIDEBAR.KEYBOARD_STEP]);
    });

    it('leaves modified and unrelated keys to the rest of the app', () => {
        const {press, steps} = mountSash('start');

        expect(press('ArrowLeft', {metaKey: true})).toBe(false);
        expect(press('ArrowLeft', {altKey: true})).toBe(false);
        expect(press('Enter')).toBe(false);

        expect(steps).toEqual([]);
    });
});
