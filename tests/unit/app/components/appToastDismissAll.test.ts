// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import type { IToastStackEntry } from '@app/composables/useFailureToast';

const toasts = ref<IToastStackEntry[]>([]);
const removedIds: Array<string | number> = [];

function createToastStub() {
    return {
        toasts,
        remove: (id: string | number) => {
            removedIds.push(id);
            toasts.value = toasts.value.map((entry) => (entry.id === id ? { ...entry, open: false } : entry));
        },
    };
}

const IconStub = defineComponent({
    name: 'AppIcon',
    setup: () => () => h('span', { class: 'icon-stub' }),
});

describe('AppToastDismissAll', () => {
    let cleanup: (() => void) | null = null;

    beforeEach(() => {
        toasts.value = [];
        removedIds.length = 0;
        vi.stubGlobal('useToast', createToastStub);
        vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
    });

    afterEach(() => {
        cleanup?.();
        cleanup = null;
        vi.unstubAllGlobals();
    });

    async function mountComponent() {
        const { default: AppToastDismissAll } = await import('@app/components/AppToastDismissAll.vue');
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(AppToastDismissAll);
        app.component('AppIcon', IconStub);
        app.mount(host);
        cleanup = () => {
            app.unmount();
            host.remove();
        };
    }

    it('stays hidden for fewer than two dismissible toasts and appears once two are open', async () => {
        await mountComponent();

        expect(document.body.querySelector('.app-toast-dismiss-all')).toBeNull();

        toasts.value = [
            { id: 'one', open: true },
            { id: 'consent', open: true, close: false },
        ];
        await nextTick();
        expect(document.body.querySelector('.app-toast-dismiss-all')).toBeNull();

        toasts.value = [
            { id: 'one', open: true },
            { id: 'two', open: true },
            { id: 'consent', open: true, close: false },
        ];
        await nextTick();

        const button = document.body.querySelector<HTMLButtonElement>('.app-toast-dismiss-all-button');
        expect(button).not.toBeNull();
        expect(button?.textContent?.trim()).toBe('common.dismissAll');
    });

    it('dismisses every dismissible toast in one click while keeping non-closeable toasts', async () => {
        const dismissedA = vi.fn();
        const dismissedB = vi.fn();
        toasts.value = [
            { id: 'err-1', open: true, 'onUpdate:open': (open) => open || dismissedA() },
            { id: 'err-2', open: true, 'onUpdate:open': (open) => open || dismissedB() },
            { id: 'consent', open: true, close: false },
        ];
        await mountComponent();

        const button = document.body.querySelector<HTMLButtonElement>('.app-toast-dismiss-all-button');
        expect(button).not.toBeNull();
        button!.click();
        await nextTick();

        expect(removedIds).toEqual(['err-1', 'err-2']);
        expect(dismissedA).toHaveBeenCalledOnce();
        expect(dismissedB).toHaveBeenCalledOnce();
        await vi.waitFor(() => {
            expect(document.body.querySelector('.app-toast-dismiss-all')).toBeNull();
        });
        expect(toasts.value.find((entry) => entry.id === 'consent')?.open).toBe(true);
    });
});
