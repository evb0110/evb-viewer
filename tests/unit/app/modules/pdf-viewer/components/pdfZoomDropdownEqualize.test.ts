// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, type App } from 'vue';
import PdfZoomDropdown from '@app/modules/pdf-viewer/components/PdfZoomDropdown.vue';

const SlotStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            slots.default?.(),
});

const PopoverStub = defineComponent({
    inheritAttrs: false,
    props: { open: { type: Boolean, default: false } },
    emits: ['update:open'],
    setup:
        (props, { slots }) =>
        () =>
            h('div', { class: 'popover-stub' }, [slots.default?.(), props.open ? slots.content?.() : null]),
});

describe('PdfZoomDropdown', () => {
    let app: App | null = null;
    let host: HTMLElement | null = null;

    afterEach(() => {
        app?.unmount();
        host?.remove();
        app = null;
        host = null;
    });

    function mountDropdown(options: { initialZoom?: number; canEqualizePageWidths?: boolean; equalizePageWidths?: boolean } = {}) {
        const canEqualizePageWidths = ref(options.canEqualizePageWidths ?? false);
        const equalizePageWidths = ref(options.equalizePageWidths ?? false);
        const open = ref(true);
        const effectiveZoom = ref(options.initialZoom ?? 1);
        const onUpdateEqualizePageWidths = vi.fn();
        const onUpdateZoom = vi.fn((level: number) => {
            effectiveZoom.value = level;
        });
        const onUpdateZoomMode = vi.fn();
        const onUpdateOpen = vi.fn((nextOpen: boolean) => {
            open.value = nextOpen;
        });

        host = document.createElement('div');
        document.body.append(host);
        app = createApp({
            render: () =>
                h(PdfZoomDropdown, {
                    zoom: 1,
                    effectiveZoom: effectiveZoom.value,
                    'onUpdate:zoom': onUpdateZoom,
                    'onUpdate:zoomMode': onUpdateZoomMode,
                    zoomMode: 'fit-width',
                    fitMode: 'width',
                    viewMode: 'single',
                    open: open.value,
                    canEqualizePageWidths: canEqualizePageWidths.value,
                    equalizePageWidths: equalizePageWidths.value,
                    'onUpdate:equalizePageWidths': onUpdateEqualizePageWidths,
                    'onUpdate:open': onUpdateOpen,
                }),
        });
        app.component('AppTooltip', SlotStub);
        app.component('AppPopover', PopoverStub);
        app.component('AppIcon', defineComponent({ props: { name: { type: String, default: '' } }, setup: () => () => h('span') }));
        app.component(
            'AppButton',
            defineComponent({
                props: { disabled: { type: Boolean, default: false } },
                emits: ['click'],
                setup:
                    (props, { slots, emit }) =>
                    () =>
                        h('button', { disabled: props.disabled, onClick: () => emit('click') }, slots.default?.()),
            }),
        );
        app.mount(host);
        return {
            host,
            canEqualizePageWidths,
            equalizePageWidths,
            open,
            onUpdateEqualizePageWidths,
            onUpdateZoom,
            onUpdateZoomMode,
            onUpdateOpen,
        };
    }

    it('allows minus at 13%, reverses a plus click and disables minus only at the floor', async () => {
        const { host } = mountDropdown({ initialZoom: 0.13 });
        const [minus, plus] = host.querySelectorAll<HTMLButtonElement>('.zoom-controls-item--step button');
        const display = () => host.querySelector('.zoom-controls-display-value')?.textContent?.trim();
        expect(minus!.disabled).toBe(false);
        plus!.click();
        await nextTick();
        expect(display()).toBe('17%');
        minus!.click();
        await nextTick();
        expect(display()).toBe('13%');
        minus!.click();
        await nextTick();
        expect(display()).toBe('10%');
        expect(minus!.disabled).toBe(true);
    });

    it('hides the toggle when the viewer does not advertise the equalizePageWidths capability', () => {
        const { host } = mountDropdown({ canEqualizePageWidths: false });
        expect(host.querySelector('.zoom-toggle-group--equalize')).toBeNull();
    });

    it('renders the toggle with pressed state, emits toggled value, and closes the popover', async () => {
        const { host, equalizePageWidths, open, onUpdateEqualizePageWidths, onUpdateOpen } = mountDropdown({
            canEqualizePageWidths: true,
            equalizePageWidths: false,
        });

        const button = host.querySelector<HTMLButtonElement>('.zoom-toggle-group--equalize .zoom-toggle-btn');
        expect(button).not.toBeNull();
        expect(button!.textContent?.trim()).toBe('zoom.equalizePageWidths');
        expect(button!.getAttribute('aria-pressed')).toBe('false');
        expect(button!.classList.contains('is-active')).toBe(false);

        button!.click();
        expect(onUpdateEqualizePageWidths).toHaveBeenCalledExactlyOnceWith(true);
        expect(onUpdateOpen).toHaveBeenCalledExactlyOnceWith(false);

        equalizePageWidths.value = true;
        open.value = true;
        await nextTick();

        const activeButton = host.querySelector<HTMLButtonElement>('.zoom-toggle-group--equalize .zoom-toggle-btn');
        expect(activeButton).not.toBeNull();
        expect(activeButton!.getAttribute('aria-pressed')).toBe('true');
        expect(activeButton!.classList.contains('is-active')).toBe(true);

        activeButton!.click();
        expect(onUpdateEqualizePageWidths).toHaveBeenLastCalledWith(false);
        expect(onUpdateOpen).toHaveBeenLastCalledWith(false);
    });

    it('closes without leaving fit mode when Enter is pressed on the unchanged zoom value', async () => {
        const { host, open, onUpdateZoom, onUpdateZoomMode, onUpdateOpen } = mountDropdown({ initialZoom: 1.37 });
        const input = host.querySelector<HTMLInputElement>('.zoom-chip-custom-input');
        expect(input).not.toBeNull();
        expect(input!.value).toBe('137');

        input!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await nextTick();
        expect(onUpdateZoom).not.toHaveBeenCalled();
        expect(onUpdateZoomMode).not.toHaveBeenCalled();
        expect(onUpdateOpen).toHaveBeenCalledExactlyOnceWith(false);

        open.value = true;
        await nextTick();
        const reopenedInput = host.querySelector<HTMLInputElement>('.zoom-chip-custom-input')!;
        reopenedInput.value = ' 137 ';
        reopenedInput.dispatchEvent(new Event('input', { bubbles: true }));
        await nextTick();
        reopenedInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await nextTick();
        expect(onUpdateZoom).not.toHaveBeenCalled();
        expect(onUpdateZoomMode).not.toHaveBeenCalled();
        expect(onUpdateOpen).toHaveBeenCalledTimes(2);

        open.value = true;
        await nextTick();
        const editedInput = host.querySelector<HTMLInputElement>('.zoom-chip-custom-input')!;
        editedInput.value = '150';
        editedInput.dispatchEvent(new Event('input', { bubbles: true }));
        await nextTick();
        editedInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await nextTick();
        expect(onUpdateZoom).toHaveBeenCalledExactlyOnceWith(1.5);
        expect(onUpdateZoomMode).toHaveBeenCalledExactlyOnceWith('custom');
        expect(onUpdateOpen).toHaveBeenCalledTimes(3);
    });
});
