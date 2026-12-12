// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, h, nextTick } from 'vue';
import PdfContextMenuBase from '@app/modules/pdf-viewer/components/PdfContextMenuBase.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

const ITEM_HEIGHT = 30;
const SCROLLPORT_HEIGHT = 100;
const ITEM_COUNT = 5;

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    vi.restoreAllMocks();
});

function rect(top: number, height: number) {
    return DOMRect.fromRect({
        x: 0,
        y: top,
        width: 120,
        height,
    });
}

/**
 * A menu taller than its scrollport: five 30 px items in a 100 px viewport
 * with a 1 px border, laid out from the menu's own scroll offset.
 */
async function mountClippedMenu() {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp({
        render: () =>
            h(PdfContextMenuBase, { visible: true }, () =>
                Array.from({ length: ITEM_COUNT }, (_, index) =>
                    h('button', {
                        type: 'button',
                        role: 'menuitem',
                        'data-index': String(index),
                    }),
                ),
            ),
    });
    app.mount(host);
    await nextTick();
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    const menu = host.querySelector<HTMLElement>('[role="menu"]')!;
    Object.defineProperty(menu, 'clientHeight', {
        configurable: true,
        value: SCROLLPORT_HEIGHT,
    });
    Object.defineProperty(menu, 'clientTop', {
        configurable: true,
        value: 1,
    });
    menu.getBoundingClientRect = () => rect(0, SCROLLPORT_HEIGHT + 2);
    const items = Array.from(menu.querySelectorAll<HTMLElement>('[role="menuitem"]'));
    for (const [index, item] of items.entries()) {
        item.getBoundingClientRect = () => rect(1 + index * ITEM_HEIGHT - menu.scrollTop, ITEM_HEIGHT);
    }
    const scrollIntoView = vi.spyOn(Element.prototype, 'scrollIntoView');

    async function press(key: string) {
        menu.dispatchEvent(
            new KeyboardEvent('keydown', {
                key,
                bubbles: true,
                cancelable: true,
            }),
        );
        await nextTick();
    }

    return {
        items,
        menu,
        press,
        scrollIntoView,
    };
}

describe('PdfContextMenuBase keyboard reveal', () => {
    it('scrolls its own scrollport so End and Home show the focused item', async () => {
        const { items, menu, press, scrollIntoView } = await mountClippedMenu();

        await press('End');

        expect(document.activeElement).toBe(items[ITEM_COUNT - 1]);
        expect(menu.scrollTop).toBe(ITEM_COUNT * ITEM_HEIGHT - SCROLLPORT_HEIGHT);

        await press('Home');

        expect(document.activeElement).toBe(items[0]);
        expect(menu.scrollTop).toBe(0);
        expect(scrollIntoView).not.toHaveBeenCalled();
    });

    it('leaves the scroll offset alone when the next item is already visible', async () => {
        const { items, menu, press } = await mountClippedMenu();

        await press('ArrowDown');
        await press('ArrowDown');

        expect(document.activeElement).toBe(items[1]);
        expect(menu.scrollTop).toBe(0);
    });
});
