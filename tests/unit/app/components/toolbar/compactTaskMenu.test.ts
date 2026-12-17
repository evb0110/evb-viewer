// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick } from 'vue';
import CompactTaskMenu from '@app/components/toolbar/CompactTaskMenu.vue';

describe('compact task menu', () => {
    let unmount: (() => void) | undefined;
    afterEach(() => {
        unmount?.();
        document.body.innerHTML = '';
        vi.restoreAllMocks();
    });

    it('moves focus over enabled commands and keeps tab close as a separate menu item', async () => {
        vi.spyOn(HTMLElement.prototype, 'scrollIntoView').mockImplementation(() => {});
        const host = document.createElement('div');
        document.body.append(host);
        const selected = vi.fn();
        const closeTab = vi.fn();
        const app = createApp(
            defineComponent({
                setup: () => () =>
                    h(CompactTaskMenu, {
                        open: true,
                        title: 'Menu',
                        items: [
                            [
                                { label: 'Unavailable', disabled: true, onSelect: selected },
                                { label: 'First', onSelect: selected },
                                { label: 'Document', compactTab: { paneId: 'pane', tabId: 'tab' }, onSelect: selected },
                                { label: 'Last', onSelect: selected },
                            ],
                        ],
                        closeTabLabel: 'Close tab',
                        onCloseTab: closeTab,
                    }),
            }),
        );
        app.component(
            'AppModal',
            defineComponent({
                setup:
                    (_, { slots }) =>
                    () =>
                        h('div', slots.body?.()),
            }),
        );
        app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
        app.component('AppButton', defineComponent({ setup: () => () => h('button', { type: 'button' }) }));
        app.mount(host);
        unmount = () => app.unmount();
        await nextTick();
        const menu = host.querySelector<HTMLElement>('[role="menu"]')!;
        const buttons = [...menu.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
        expect(buttons.map((button) => button.getAttribute('aria-label') || button.textContent?.trim())).toEqual([
            'Unavailable',
            'First',
            'Document',
            'Close tab: Document',
            'Last',
        ]);
        const first = buttons[1]!;
        expect(first.tabIndex).toBe(0);
        first.focus();
        first.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true, cancelable: true }));
        expect(document.activeElement).toBe(buttons[4]);
        buttons[4]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true, cancelable: true }));
        expect(document.activeElement).toBe(first);
        buttons[3]!.click();
        expect(closeTab).toHaveBeenCalledWith({ paneId: 'pane', tabId: 'tab' });
        expect(selected).not.toHaveBeenCalled();
    });
    it('returns one level when the modal close control is used in a submenu', async () => {
        const host = document.createElement('div');
        document.body.append(host);
        const back = vi.fn();
        const closed = vi.fn();
        const app = createApp(
            defineComponent({
                setup: () => () =>
                    h(CompactTaskMenu, {
                        open: true,
                        title: 'Menu',
                        canGoBack: true,
                        items: [[{ label: 'Back', onSelect: () => {} }]],
                        onBack: back,
                        'onUpdate:open': closed,
                    }),
            }),
        );
        app.component(
            'AppModal',
            defineComponent({
                emits: ['update:open'],
                setup:
                    (_, { slots, emit }) =>
                    () =>
                        h('div', [h('button', { onClick: () => emit('update:open', false) }, 'Close'), ...(slots.body?.() ?? [])]),
            }),
        );
        app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
        app.component('AppButton', defineComponent({ setup: () => () => h('button', { type: 'button' }) }));
        app.mount(host);
        unmount = () => app.unmount();
        await nextTick();
        host.querySelector<HTMLButtonElement>('button')!.click();
        expect(back).toHaveBeenCalledOnce();
        expect(closed).not.toHaveBeenCalled();
    });
});
