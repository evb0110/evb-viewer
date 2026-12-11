// @vitest-environment happy-dom

import {afterEach, describe, expect, it, vi} from 'vitest';
import {createApp, defineComponent, h, nextTick, ref, type App} from 'vue';
import PdfZoomDropdown from '@app/modules/pdf-viewer/components/PdfZoomDropdown.vue';

const SlotStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, {slots}) =>
        () =>
            slots.default?.(),
});

const PopoverStub = defineComponent({
    inheritAttrs: false,
    props: {open: {type: Boolean, default: false}},
    emits: ['update:open'],
    setup:
        (props, {slots}) =>
        () =>
            h('div', {class: 'popover-stub'}, [slots.default?.(), props.open ? slots.content?.() : null]),
});

describe('PdfZoomDropdown equalize page widths toggle', () => {
    let app: App | null = null;
    let host: HTMLElement | null = null;

    afterEach(() => {
        app?.unmount();
        host?.remove();
        app = null;
        host = null;
    });

    function mountDropdown(options: {canEqualizePageWidths?: boolean; equalizePageWidths?: boolean} = {}) {
        const canEqualizePageWidths = ref(options.canEqualizePageWidths ?? false);
        const equalizePageWidths = ref(options.equalizePageWidths ?? false);
        const open = ref(true);
        const onUpdateEqualizePageWidths = vi.fn();
        const onUpdateOpen = vi.fn((nextOpen: boolean) => {
            open.value = nextOpen;
        });

        host = document.createElement('div');
        document.body.append(host);
        app = createApp({
            render: () =>
                h(PdfZoomDropdown, {
                    zoom: 1,
                    effectiveZoom: 1,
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
        app.component('UPopover', PopoverStub);
        app.component('UIcon', defineComponent({props: {name: {type: String, default: ''}}, setup: () => () => h('span')}));
        app.component(
            'UButton',
            defineComponent({
                props: {disabled: {type: Boolean, default: false}},
                emits: ['click'],
                setup:
                    (props, {slots, emit}) =>
                    () =>
                        h('button', {disabled: props.disabled, onClick: () => emit('click')}, slots.default?.()),
            }),
        );
        app.mount(host);
        return {
            host,
            canEqualizePageWidths,
            equalizePageWidths,
            open,
            onUpdateEqualizePageWidths,
            onUpdateOpen,
        };
    }

    it('hides the toggle when the viewer does not advertise the equalizePageWidths capability', () => {
        const {host} = mountDropdown({canEqualizePageWidths: false});
        expect(host.querySelector('.zoom-toggle-group--equalize')).toBeNull();
    });

    it('renders the toggle with pressed state, emits toggled value, and closes the popover', async () => {
        const {host, equalizePageWidths, open, onUpdateEqualizePageWidths, onUpdateOpen} = mountDropdown({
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
});
