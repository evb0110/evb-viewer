// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import DocumentBookmarkToolbar from '@app/components/document-viewer/DocumentBookmarkToolbar.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

const PassThrough = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            slots.default?.(),
});
const ButtonStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { attrs }) =>
        () =>
            h('button', {
                ...attrs,
                type: 'button',
            }),
});

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

async function mountToolbar() {
    const props = reactive({ selectedDeleteCount: 0 });
    const removals: unknown[] = [];
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(() =>
        h(DocumentBookmarkToolbar, {
            displayMode: 'current-expanded',
            editable: true,
            isEditMode: true,
            selectedDeleteCount: props.selectedDeleteCount,
            'onRemove-selected-bookmarks': () => removals.push(true),
        }),
    );
    app.component('AppTooltip', PassThrough);
    app.component('AppButton', ButtonStub);
    app.mount(host);
    await nextTick();
    activeUnmounts.add(() => {
        app.unmount();
        host.remove();
    });
    return {
        host,
        props,
        removals,
        slot: () => host.querySelector<HTMLElement>('[data-testid="bookmarks-remove-selected-slot"]')!,
    };
}

describe('DocumentBookmarkToolbar', () => {
    it('keeps the delete slot in edit mode so selecting a bookmark does not reflow the toolbar', async () => {
        const { host, props, removals, slot } = await mountToolbar();
        const buttonCount = () => host.querySelectorAll('button').length;

        const emptyButtonCount = buttonCount();
        expect(slot().classList.contains('is-reserved')).toBe(true);
        expect(slot().inert).toBe(true);

        props.selectedDeleteCount = 2;
        await nextTick();

        expect(buttonCount()).toBe(emptyButtonCount);
        expect(slot().classList.contains('is-reserved')).toBe(false);
        expect(slot().inert).toBe(false);
        slot().querySelector('button')!.click();
        expect(removals).toHaveLength(1);
    });
});
