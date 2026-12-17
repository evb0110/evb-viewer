// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import WorkspaceSidebarHost from '@app/modules/workspace-shell/components/layout/WorkspaceSidebarHost.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

const activeUnmounts: Array<() => void> = [];

afterEach(() => {
    while (activeUnmounts.length > 0) {
        activeUnmounts.pop()?.();
    }
    document.body.replaceChildren();
});

describe('WorkspaceSidebarHost overlay accessibility', () => {
    it('exposes dialog semantics, traps Tab focus, makes viewer inert, dismisses on Escape, and restores focus on close', async () => {
        const showSidebar = ref(false);
        const isActive = ref(true);
        const dismissed = vi.fn(() => {
            showSidebar.value = false;
        });

        const opener = document.createElement('button');
        opener.textContent = 'Toggle sidebar';
        document.body.append(opener);
        opener.focus();

        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(
            defineComponent({
                setup: () => () =>
                    h(
                        WorkspaceSidebarHost,
                        {
                            isActive: isActive.value,
                            showSidebar: showSidebar.value,
                            sidebarContentWidth: 280,
                            sidebarMaxWidth: 360,
                            isResizingSidebar: false,
                            isOverlay: true,
                            resizeAriaLabel: 'sidebar.resize',
                            onDismiss: dismissed,
                        },
                        {
                            sidebar: () =>
                                h('div', [
                                    h('button', { type: 'button', 'data-sidebar-action': '' }, 'Sidebar action'),
                                    h('div', { style: 'display: none' }, [h('input', { type: 'text', 'data-hidden-search': '' })]),
                                    h('div', { inert: '' }, [h('button', { type: 'button', 'data-inert-action': '' }, 'Inert action')]),
                                ]),
                            default: () => h('div', 'Viewer content'),
                        },
                    ),
            }),
        );
        app.component(
            'AppButton',
            defineComponent({
                inheritAttrs: false,
                setup:
                    (_props, { attrs }) =>
                    () =>
                        h('button', {
                            ...attrs,
                            type: 'button',
                        }),
            }),
        );
        app.mount(host);
        activeUnmounts.push(() => {
            app.unmount();
            host.remove();
            opener.remove();
        });

        showSidebar.value = true;
        await nextTick();
        await nextTick();

        const wrapper = host.querySelector<HTMLElement>('.sidebar-wrapper')!;
        const viewer = host.querySelector<HTMLElement>('.workspace-main__viewer')!;
        const closeButton = wrapper.querySelector<HTMLElement>('.sidebar-close')!;
        const sidebarAction = wrapper.querySelector<HTMLElement>('[data-sidebar-action]')!;

        expect(wrapper.getAttribute('role')).toBe('dialog');
        expect(wrapper.getAttribute('aria-modal')).toBe('true');
        expect(wrapper.getAttribute('aria-label')).toBe('sidebar.panelLabel');
        expect(viewer.hasAttribute('inert')).toBe(true);
        expect(document.activeElement).toBe(closeButton);

        // Shift+Tab from first control skips hidden/inert controls and wraps to the last visible control.
        wrapper.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'Tab',
                shiftKey: true,
                bubbles: true,
                cancelable: true,
            }),
        );
        expect(document.activeElement).toBe(sidebarAction);

        // Tab from the last visible control wraps back to the close button instead of escaping into hidden/inert nodes.
        wrapper.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'Tab',
                shiftKey: false,
                bubbles: true,
                cancelable: true,
            }),
        );
        expect(document.activeElement).toBe(closeButton);

        // Inactive hidden workspaces must not consume window Escape.
        isActive.value = false;
        await nextTick();
        window.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'Escape',
                bubbles: true,
                cancelable: true,
            }),
        );
        expect(dismissed).not.toHaveBeenCalled();

        isActive.value = true;
        await nextTick();
        window.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'Escape',
                bubbles: true,
                cancelable: true,
            }),
        );
        await nextTick();
        await nextTick();

        expect(dismissed).toHaveBeenCalledOnce();
        expect(wrapper.hasAttribute('role')).toBe(false);
        expect(viewer.hasAttribute('inert')).toBe(false);
        expect(document.activeElement).toBe(opener);

        // The More tools item disappears when it opens the sidebar. Return to the stable More tools trigger.
        const fallback = document.createElement('button');
        fallback.dataset.compactOverflowTrigger = '';
        document.body.append(fallback);
        showSidebar.value = true;
        await nextTick();
        await nextTick();
        opener.remove();
        showSidebar.value = false;
        await nextTick();
        await nextTick();
        expect(document.activeElement).toBe(fallback);
        fallback.remove();
    });
});
