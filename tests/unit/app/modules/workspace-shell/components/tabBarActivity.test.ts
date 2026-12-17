// @vitest-environment happy-dom
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, type App } from 'vue';
import TabBar from '@app/modules/workspace-shell/components/layout/TabBar.vue';
import type { TTabView } from '@app/types/tabs';

vi.mock('@app/utils/platformWindowTabs', () => ({
    canUseNativeWindowTabTransfers: () => false,
    getWindowTabsCapability: () => ({ listTargetWindows: async () => [] }),
}));

const SlotStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            slots.default?.(),
});

function createTab(id: string, overrides: Partial<TTabView> = {}): TTabView {
    return { id, fileName: `${id}.pdf`, originalPath: null, isDirty: false, isDjvu: false, isBusy: false, ...overrides };
}

describe('the tab bar', () => {
    const tabs = ref<TTabView[]>([]);
    const activeTabId = ref<string | null>(null);
    let app!: App;
    let host!: HTMLElement;
    let scrollIntoView!: ReturnType<typeof vi.fn>;

    beforeEach(() => {
        vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
        scrollIntoView = vi.fn();
        // happy-dom does not lay out or scroll; the call is what the strip asks for.
        Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', { configurable: true, writable: true, value: scrollIntoView });
        tabs.value = ['one', 'two', 'three', 'four', 'five'].map((id) => createTab(id));
        activeTabId.value = 'one';
        app = createApp(
            defineComponent({
                setup: () => () =>
                    h(TabBar, {
                        tabs: tabs.value,
                        activeTabId: activeTabId.value,
                        onActivate: (id: string) => {
                            activeTabId.value = id;
                        },
                    }),
            }),
        );
        app.component('AppTooltip', SlotStub);
        app.component('AppDropdownMenu', SlotStub);
        app.component('AppIcon', SlotStub);
        host = document.createElement('div');
        document.body.append(host);
        app.mount(host);
    });

    afterEach(() => {
        app.unmount();
        host.remove();
        Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
        vi.unstubAllGlobals();
    });

    const tab = (id: string) => host.querySelector<HTMLElement>(`[data-tab-id="${id}"]`)!;
    const structure = (element: Element): unknown => ({
        tag: element.tagName,
        className: [...element.classList].filter((name) => name !== 'is-visible').join(' '),
        children: [...element.children].map(structure),
    });

    it('marks a tab whose document runs a job in the close slot the dirty dot uses, adding no element', async () => {
        tabs.value = [createTab('idle'), createTab('busy', { isBusy: true }), createTab('both', { isBusy: true, isDirty: true })];
        activeTabId.value = 'idle';
        await nextTick();

        expect(tab('busy').classList.contains('is-busy')).toBe(true);
        expect(tab('idle').classList.contains('is-busy')).toBe(false);
        // The mark is painted on the existing close button, so the tab keeps the idle tab's elements and width.
        expect([...tab('busy').children].map(structure)).toEqual([...tab('idle').children].map(structure));
        // Busy and dirty together: the busy mark shows; the dirty dot returns when the job ends.
        expect([...tab('both').classList]).toEqual(expect.arrayContaining(['is-busy', 'is-dirty']));
        expect(tab('busy').getAttribute('aria-description')).toBe('tabs.busy');
        expect(tab('both').getAttribute('aria-description')).toBe('tabs.busy · tabs.unsavedChanges');

        tabs.value = tabs.value.map((current) => ({ ...current, isBusy: false }));
        await nextTick();
        expect(tab('both').classList.contains('is-busy')).toBe(false);
        expect(tab('both').classList.contains('is-dirty')).toBe(true);
        const tabBarSource = readFileSync('app/modules/workspace-shell/components/layout/TabBar.vue', 'utf8');
        expect(tabBarSource).toContain('.tab.is-busy:not(.is-active) .tab-close::before');
        expect(tabBarSource).not.toMatch(/\.tab\.is-busy\s+\.tab-close/u);
    });

    it('scrolls the tab that becomes active into view', async () => {
        activeTabId.value = 'five';
        await nextTick();
        expect(scrollIntoView).toHaveBeenCalledOnce();
        expect(scrollIntoView.mock.contexts[0]).toBe(tab('five'));
        expect(scrollIntoView).toHaveBeenCalledWith({ inline: 'nearest', block: 'nearest' });
    });

    it('leaves the strip in place while a reorder drag activates the tab it lifts', async () => {
        const dragged = tab('three');
        dragged.setPointerCapture = vi.fn();
        dragged.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, clientX: 100, pointerId: 1 }));
        // The drag listens on the pressed tab once Vue has bound it.
        await nextTick();
        dragged.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, clientX: 140, pointerId: 1 }));
        await nextTick();
        expect(activeTabId.value).toBe('three');
        expect(scrollIntoView).not.toHaveBeenCalled();
        dragged.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, clientX: 140, pointerId: 1 }));
        await nextTick();
    });
});
