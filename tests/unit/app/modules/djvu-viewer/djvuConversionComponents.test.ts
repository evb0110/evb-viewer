// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, type VNode } from 'vue';
import DjvuBanner from '@app/modules/djvu-viewer/components/DjvuBanner.vue';
import DjvuConversionOverlay from '@app/modules/djvu-viewer/components/DjvuConversionOverlay.vue';
import DjvuConvertDialog from '@app/modules/djvu-viewer/components/DjvuConvertDialog.vue';
import { setBrowserPlatformApi } from '@app/utils/platform';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IDjvuInfo, IDjvuPageSize } from '@contracts/electronApiDjvu';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';

const ButtonStub = defineComponent({
    props: {
        label: String,
        disabled: Boolean,
        loading: Boolean,
    },
    setup:
        (props, { slots }) =>
        () =>
            h('button', { disabled: props.disabled || props.loading }, [slots.leading?.(), props.label]),
});

const ModalStub = defineComponent({
    props: { open: Boolean },
    setup:
        (props, { slots }) =>
        () =>
            props.open ? h('div', { role: 'dialog' }, [slots.body?.(), slots.footer?.({ close: () => {} })]) : null,
});

const CheckboxStub = defineComponent({
    props: {
        modelValue: Boolean,
        label: String,
        disabled: Boolean,
    },
    setup: (props) => () =>
        h('label', [h('input', { type: 'checkbox', checked: props.modelValue, disabled: props.disabled }), props.label]),
});

const EmptyStub = defineComponent({ setup: () => () => null });
const cleanups = new Set<() => void>();

function mount(render: () => VNode) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(defineComponent({ setup: () => render }));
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
    app.component('AppButton', ButtonStub);
    app.component('AppModal', ModalStub);
    app.component('AppCheckbox', CheckboxStub);
    app.component('AppBadge', EmptyStub);
    app.component('AppCollapsible', EmptyStub);
    app.component('AppRadioGroup', EmptyStub);
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.mount(host);
    cleanups.add(() => {
        app.unmount();
        host.remove();
    });
    return host;
}

afterEach(async () => {
    for (const cleanup of cleanups) {
        cleanup();
    }
    cleanups.clear();
    await nextTick();
});

function press(element: HTMLElement, key: string, shiftKey = false) {
    const event = new KeyboardEvent('keydown', { key, shiftKey, bubbles: true, cancelable: true });
    element.dispatchEvent(event);
    return event;
}

describe('DjvuConversionOverlay', () => {
    it('keeps focus on controls outside the converting pane and handles keys within it', async () => {
        const converting = ref(false);
        const modal = ref(true);
        const cancel = vi.fn();
        const host = mount(() =>
            h('main', [
                h('input', { id: 'toolbar-page' }),
                h('button', { id: 'tab' }, 'Other tab'),
                h('section', [
                    h('div', { id: 'pane-content' }, [h('button', { id: 'start' }, 'Start conversion')]),
                    h('div', { id: 'already-inert', inert: true }),
                    h(DjvuConversionOverlay, {
                        isConverting: converting.value,
                        modal: modal.value,
                        percent: 42,
                        phase: 'converting',
                        onCancel: cancel,
                    }),
                ]),
                h('button', { id: 'other-pane' }, 'Other pane control'),
            ]),
        );
        const start = host.querySelector<HTMLButtonElement>('#start')!;
        start.focus();
        converting.value = true;
        await nextTick();
        await nextTick();

        const overlay = host.querySelector<HTMLElement>('[role="dialog"]')!;
        const cancelButton = overlay.querySelector<HTMLButtonElement>('button')!;
        const paneContent = host.querySelector<HTMLElement>('#pane-content')!;
        expect(document.activeElement).toBe(cancelButton);
        expect(paneContent.inert).toBe(true);

        for (const selector of ['#toolbar-page', '#tab', '#other-pane']) {
            const control = host.querySelector<HTMLElement>(selector)!;
            control.focus();
            expect(document.activeElement).toBe(control);
            expect(control.closest('[inert]')).toBeNull();
            expect(paneContent.inert).toBe(true);
            expect(press(control, 'Escape').defaultPrevented).toBe(false);
        }
        expect(cancel).not.toHaveBeenCalled();

        overlay.focus();
        expect(press(overlay, 'Tab').defaultPrevented).toBe(true);
        expect(document.activeElement).toBe(cancelButton);
        expect(press(cancelButton, 'Tab', true).defaultPrevented).toBe(true);
        expect(document.activeElement).toBe(cancelButton);
        expect(press(cancelButton, 'Escape').defaultPrevented).toBe(true);
        expect(cancel).toHaveBeenCalledOnce();

        const tab = host.querySelector<HTMLButtonElement>('#tab')!;
        tab.focus();
        modal.value = false;
        await nextTick();
        await nextTick();
        expect(document.activeElement).toBe(tab);
        expect(paneContent.inert).toBe(true);

        converting.value = false;
        await nextTick();
        expect(document.activeElement).toBe(tab);
        expect(paneContent.inert).toBe(false);
        expect(host.querySelector<HTMLElement>('#already-inert')!.inert).toBe(true);
    });

    it('keeps Cancel outside the status body and reuses the clock slot across phases', async () => {
        const phase = ref<'converting' | 'assembling'>('converting');
        const host = mount(() => h(DjvuConversionOverlay, { isConverting: true, modal: false, percent: 42, phase: phase.value }));
        const status = host.querySelector('[role="status"]')!;
        const body = status.querySelector('.app-progress-overlay-body')!;
        const cancel = status.querySelector('button')!;
        const clock = body.querySelector('.app-progress-overlay-sub-detail')!;
        expect(status.getAttribute('aria-live')).toBe('polite');
        expect(body.contains(status.querySelector('[role="progressbar"]'))).toBe(true);
        expect(cancel.parentElement).toBe(body.parentElement);
        expect(clock.getAttribute('aria-hidden')).toBe('true');
        expect(clock.textContent?.trim()).toBe('');

        phase.value = 'assembling';
        await nextTick();
        expect(body.querySelector('.app-progress-overlay-sub-detail')).toBe(clock);
        expect(clock.getAttribute('aria-hidden')).toBeNull();
        expect(clock.textContent?.trim()).toBe('0:00');
    });

    it('closes the overlay and restores pane inertness when handoff switches to opening', async () => {
        const phase = ref<'assembling' | 'opening'>('assembling');
        const host = mount(() =>
            h('section', [
                h('div', { id: 'pane-content' }, [h('button', { id: 'page' }, 'Page')]),
                h(DjvuConversionOverlay, {
                    isConverting: true,
                    modal: true,
                    percent: 100,
                    phase: phase.value,
                }),
            ]),
        );
        await nextTick();
        await nextTick();

        const paneContent = host.querySelector<HTMLElement>('#pane-content')!;
        expect(host.querySelector('[role="dialog"]')).not.toBeNull();
        expect(paneContent.inert).toBe(true);

        phase.value = 'opening';
        await nextTick();
        await nextTick();
        expect(host.querySelector('[role="dialog"]')).toBeNull();
        expect(host.querySelector('.app-progress-overlay')).toBeNull();
        expect(paneContent.inert).toBe(false);
    });
});

describe('DjvuBanner', () => {
    it('keeps the read-only explanation and both actions inside the banner query container', () => {
        const convert = vi.fn();
        const dismiss = vi.fn();
        const host = mount(() => h(DjvuBanner, { onConvert: convert, onDismiss: dismiss }));
        const banner = host.querySelector('.djvu-banner')!;
        const text = banner.querySelector('.djvu-banner-text')!;
        const actions = banner.querySelector('.djvu-banner-actions')!;
        expect(text.textContent?.trim()).toBe('djvu.bannerHint');
        expect(text.nextElementSibling).toBe(actions);
        actions.querySelector<HTMLButtonElement>('[data-focus-restore="djvu-convert"]')!.click();
        actions.querySelector<HTMLButtonElement>('[aria-label="common.close"]')!.click();
        expect(convert).toHaveBeenCalledOnce();
        expect(dismiss).toHaveBeenCalledOnce();
    });
});

describe('DjvuConvertDialog', () => {
    it.each([true, false])('keeps progress with the metadata and Convert label-only (bookmarks: %s)', async (hasBookmarks) => {
        const info = Promise.withResolvers<IDjvuInfo>();
        const pageSizes = Promise.withResolvers<IDjvuPageSize[]>();
        setBrowserPlatformApi(
            createPlatformApiFixture({
                overrides: { djvu: { getInfo: () => info.promise, getPageSizes: () => pageSizes.promise } },
            }),
        );
        const open = ref(false);
        const djvuPath = requireDocumentRef('/documents/book.djvu');
        const host = mount(() => h(DjvuConvertDialog, { open: open.value, djvuPath }));
        open.value = true;
        await nextTick();

        const metadata = host.querySelector('dl')!;
        const convert = Array.from(host.querySelectorAll('button')).find((button) => button.textContent?.trim() === 'common.convert')!;
        const option = host.querySelector('.convert-option')!;
        expect(
            Array.from(metadata.querySelectorAll('.convert-info-row'), (row) => Array.from(row.children, (cell) => cell.tagName)),
        ).toEqual([
            ['DT', 'DD'],
            ['DT', 'DD'],
            ['DT', 'DD'],
        ]);
        expect(Array.from(metadata.querySelectorAll('dd'), (value) => value.textContent)).toEqual([
            'book.djvu',
            'common.loading',
            'common.loading',
        ]);
        expect(option.classList.contains('is-unavailable')).toBe(false);
        expect(option.querySelector('input')?.disabled).toBe(true);
        expect(option.querySelector('input')?.checked).toBe(false);
        expect(convert.disabled).toBe(true);
        expect(convert.getAttribute('aria-busy')).toBe('true');
        expect(convert.childElementCount).toBe(0);
        expect(metadata.querySelector('.app-spin')).not.toBeNull();

        info.resolve({ pageCount: 18, sourceDpi: 300, hasBookmarks, hasText: false, metadata: {} });
        await info.promise;
        await nextTick();
        expect(Array.from(metadata.querySelectorAll('dd'), (value) => value.textContent)).toEqual([
            'book.djvu',
            '18',
            '300 common.unitDpi',
        ]);
        expect(option.classList.contains('is-unavailable')).toBe(false);
        expect(option.querySelector('input')?.disabled).toBe(!hasBookmarks);
        expect(option.querySelector('input')?.checked).toBe(hasBookmarks);
        expect(convert.disabled).toBe(true);
        expect(convert.getAttribute('aria-busy')).toBe('true');
        expect(metadata.querySelector('.app-spin')).not.toBeNull();

        pageSizes.resolve([]);
        await vi.waitFor(() => expect(convert.disabled).toBe(false));
        expect(host.querySelector('.convert-option')).toBe(option);
        expect(option.classList.contains('is-unavailable')).toBe(false);
        expect(option.querySelector('input')?.disabled).toBe(!hasBookmarks);
        expect(option.querySelector('input')?.checked).toBe(hasBookmarks);
        expect(convert.getAttribute('aria-busy')).toBe('false');
        expect(convert.childElementCount).toBe(0);
        expect(metadata.querySelector('.app-spin')).toBeNull();
    });

    it('surfaces getInfo failures, keeps Convert disabled until retry succeeds, and preserves bookmarks after retry', async () => {
        const getInfo = vi
            .fn<() => Promise<IDjvuInfo>>()
            .mockRejectedValueOnce(new Error('DjVu job blocked on low memory for 20000ms'))
            .mockResolvedValueOnce({ pageCount: 12, sourceDpi: 300, hasBookmarks: true, hasText: false, metadata: {} });
        const getPageSizes = vi.fn<() => Promise<IDjvuPageSize[]>>().mockResolvedValue([]);
        setBrowserPlatformApi(
            createPlatformApiFixture({
                overrides: { djvu: { getInfo, getPageSizes } },
            }),
        );

        const open = ref(false);
        const onConvert = vi.fn();
        const djvuPath = requireDocumentRef('/documents/bookmarked.djvu');
        const host = mount(() => h(DjvuConvertDialog, { open: open.value, djvuPath, onConvert }));
        open.value = true;
        await nextTick();

        await vi.waitFor(() => expect(host.querySelector('[role="alert"]')?.textContent).toContain('20000ms'));
        const convert = Array.from(host.querySelectorAll('button')).find((button) => button.textContent?.trim() === 'common.convert')!;
        expect(convert.disabled).toBe(true);
        expect(convert.getAttribute('aria-busy')).toBe('false');
        expect(host.querySelector('dl .app-spin')).toBeNull();
        convert.click();
        expect(onConvert).not.toHaveBeenCalled();

        const retry = Array.from(host.querySelectorAll('button')).find((button) => button.textContent?.trim() === 'common.retry')!;
        retry.click();

        await vi.waitFor(() => expect(convert.disabled).toBe(false));
        expect(host.querySelector('[role="alert"]')).toBeNull();
        convert.click();
        expect(onConvert).toHaveBeenCalledOnce();
        expect(onConvert.mock.calls[0]?.[1]).toBe(true);
    });
});
