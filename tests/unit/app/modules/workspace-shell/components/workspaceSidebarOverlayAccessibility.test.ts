// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import {afterEach, describe, expect, it, vi} from 'vitest';
import {createApp, defineComponent, h, nextTick, ref} from 'vue';
import WorkspaceSidebarHost from '@app/modules/workspace-shell/components/layout/WorkspaceSidebarHost.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({t: (key: string) => key}),
}));

const activeUnmounts: Array<() => void> = [];

afterEach(() => {
    while (activeUnmounts.length > 0) {
        activeUnmounts.pop()?.();
    }
    document.body.replaceChildren();
});

describe('WorkspaceSidebarHost overlay accessibility', () => {
    it('exposes dialog semantics, dismisses on Escape, and restores focus on close', async () => {
        const showSidebar = ref(false);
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
                            showSidebar: showSidebar.value,
                            sidebarContentWidth: 280,
                            sidebarMaxWidth: 360,
                            isResizingSidebar: false,
                            isOverlay: true,
                            resizeAriaLabel: 'sidebar.resize',
                            onDismiss: dismissed,
                        },
                        {
                            sidebar: () => h('div', 'Sidebar content'),
                            default: () => h('div', 'Viewer content'),
                        },
                    ),
            }),
        );
        app.component(
            'UButton',
            defineComponent({
                inheritAttrs: false,
                setup:
                    (_props, {attrs}) =>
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
        expect(wrapper.getAttribute('role')).toBe('dialog');
        expect(wrapper.getAttribute('aria-modal')).toBe('true');
        expect(wrapper.getAttribute('aria-label')).toBe('sidebar.panelLabel');
        expect(wrapper.contains(document.activeElement)).toBe(true);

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
        expect(document.activeElement).toBe(opener);
    });
});
