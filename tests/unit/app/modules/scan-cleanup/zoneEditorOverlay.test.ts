// @vitest-environment happy-dom

import { describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick } from 'vue';
import ZoneEditorOverlay from '@app/modules/scan-cleanup/components/preview/ZoneEditorOverlay.vue';
import type { IScanCleanupManualZones } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { SCAN_CLEANUP_INPUT_MAX_ZONES_PER_PAGE } from '@contracts/scan-cleanup/inputLimits';

vi.mock('@app/composables/useTypedI18n', () => ({ useTypedI18n: () => ({ t: (key: string) => key }) }));

function mountZones(count = 0) {
    const zones: IScanCleanupManualZones = {
        picture: [],
        fill: Array.from({ length: count }, () => ({
            rotationDegrees: 0,
            points: [
                { xNormalized: 0.5, yNormalized: 0.5 },
                { xNormalized: 0.6, yNormalized: 0.5 },
                { xNormalized: 0.6, yNormalized: 0.6 },
                { xNormalized: 0.5, yNormalized: 0.6 },
            ],
        })),
    };
    const changed = vi.fn();
    const selected = vi.fn();
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(ZoneEditorOverlay, {
                    frame: { left: 0, top: 0, width: 100, height: 100 },
                    manualZones: zones,
                    selected: null,
                    rotationDegrees: 0,
                    zoneKind: 'fill',
                    'onUpdate:manualZones': changed,
                    'onUpdate:selected': selected,
                }),
        }),
    );
    app.component('AppButton', defineComponent({ setup: () => () => h('button') }));
    app.mount(host);
    const overlay = host.querySelector<HTMLElement>('.zone-editor-overlay')!;
    const canvas = host.querySelector<SVGElement>('.zone-editor-polygons')!;
    vi.spyOn(overlay, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 100, 100));
    overlay.setPointerCapture = vi.fn();
    overlay.hasPointerCapture = vi.fn(() => false);
    overlay.releasePointerCapture = vi.fn();
    const send = (target: EventTarget, type: string, pointerId: number, x = 10, y = 10) =>
        target.dispatchEvent(
            new PointerEvent(type, {
                pointerId,
                pointerType: 'touch',
                button: 0,
                buttons: type === 'pointerup' ? 0 : 1,
                clientX: x,
                clientY: y,
                bubbles: true,
            }),
        );
    return {
        overlay,
        canvas,
        changed,
        selected,
        send,
        close: () => {
            app.unmount();
            host.remove();
        },
    };
}

describe('Scan Cleanup zone drawing', () => {
    it('does not replace or cancel the first gesture with a second pointer', async () => {
        const editor = mountZones();
        try {
            editor.send(editor.canvas, 'pointerdown', 1);
            editor.send(editor.canvas, 'pointerdown', 2, 50, 50);
            editor.send(editor.overlay, 'pointercancel', 2, 50, 50);
            editor.send(editor.overlay, 'pointerup', 1, 30, 30);
            await nextTick();
            expect(editor.changed).toHaveBeenCalledTimes(1);
            expect(editor.changed.mock.calls[0]![0].fill[0].points).toEqual([
                { xNormalized: 0.1, yNormalized: 0.1 },
                { xNormalized: 0.3, yNormalized: 0.1 },
                { xNormalized: 0.3, yNormalized: 0.3 },
                { xNormalized: 0.1, yNormalized: 0.3 },
            ]);
        } finally {
            editor.close();
        }
    });

    it.each([SCAN_CLEANUP_INPUT_MAX_ZONES_PER_PAGE - 1, SCAN_CLEANUP_INPUT_MAX_ZONES_PER_PAGE])(
        'never creates a zone above the engine limit (existing %s)',
        async (count) => {
            const editor = mountZones(count);
            try {
                editor.send(editor.canvas, 'pointerdown', 1);
                editor.send(editor.overlay, 'pointerup', 1, 30, 30);
                await nextTick();
                if (count === SCAN_CLEANUP_INPUT_MAX_ZONES_PER_PAGE) {
                    expect(editor.changed).not.toHaveBeenCalled();
                } else {
                    expect(editor.changed).toHaveBeenCalledTimes(1);
                    expect(editor.changed.mock.calls[0]![0].fill).toHaveLength(SCAN_CLEANUP_INPUT_MAX_ZONES_PER_PAGE);
                }
            } finally {
                editor.close();
            }
        },
    );

    it('adds the first zone from the keyboard and selects it, so its corners can be moved by key', async () => {
        const editor = mountZones();
        try {
            editor.overlay.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
            await nextTick();
            expect(editor.changed).toHaveBeenCalledTimes(1);
            expect(editor.changed.mock.calls[0]![0].fill[0].points).toEqual([
                { xNormalized: 0.25, yNormalized: 0.25 },
                { xNormalized: 0.75, yNormalized: 0.25 },
                { xNormalized: 0.75, yNormalized: 0.75 },
                { xNormalized: 0.25, yNormalized: 0.75 },
            ]);
            expect(editor.selected).toHaveBeenCalledWith({ kind: 'fill', index: 0 });
        } finally {
            editor.close();
        }
    });

    it('leaves Enter on an existing zone to that zone', async () => {
        const editor = mountZones(1);
        try {
            editor.canvas
                .querySelector('.zone-editor-polygon')!
                .dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
            await nextTick();
            expect(editor.changed).not.toHaveBeenCalled();
        } finally {
            editor.close();
        }
    });
});
