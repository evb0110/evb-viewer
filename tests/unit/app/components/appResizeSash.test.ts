// @vitest-environment happy-dom

import { afterEach, describe, expect, it } from 'vitest';
import { createApp, h } from 'vue';
import AppResizeSash from '@app/components/AppResizeSash.vue';
import { SIDEBAR } from '@app/constants/pdfLayout';
import type { TResizablePanelEdge } from '@app/composables/useResizablePanelWidth';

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
        const event = new KeyboardEvent('keydown', { key, cancelable: true, ...init });
        sash.dispatchEvent(event);
        return event.defaultPrevented;
    };
    return { steps, press };
}

afterEach(() => {
    unmountHost?.();
});

describe('AppResizeSash', () => {
    it('widens a panel docked at the end with the left arrow, which moves its sash outward', () => {
        const { press, steps } = mountSash('start');

        expect(press('ArrowLeft')).toBe(true);
        expect(press('ArrowRight')).toBe(true);
        press('Home');
        press('End');

        expect(steps).toEqual([SIDEBAR.KEYBOARD_STEP, -SIDEBAR.KEYBOARD_STEP, Number.NEGATIVE_INFINITY, Number.POSITIVE_INFINITY]);
    });
});
