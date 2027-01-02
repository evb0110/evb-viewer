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

async function mountToolbar(overrides: { editable?: boolean; isEditMode?: boolean; selectedDeleteCount?: number } = {}) {
    const props = reactive({
        editable: overrides.editable ?? true,
        isEditMode: overrides.isEditMode ?? true,
        selectedDeleteCount: overrides.selectedDeleteCount ?? 0,
    });
    const removals: unknown[] = [];
    const editToggles: unknown[] = [];
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(() =>
        h(DocumentBookmarkToolbar, {
            displayMode: 'current-expanded',
            editable: props.editable,
            isEditMode: props.isEditMode,
            selectedDeleteCount: props.selectedDeleteCount,
            'onRemove-selected-bookmarks': () => removals.push(true),
            'onToggle-edit-mode': () => editToggles.push(true),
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
        editToggles,
        slot: () => host.querySelector<HTMLElement>('[data-testid="bookmarks-remove-selected-slot"]')!,
    };
}

describe('DocumentBookmarkToolbar', () => {
    it('keeps the delete button visible and disabled in edit mode until a bookmark is selected', async () => {
        const { host, props, removals, slot } = await mountToolbar();
        const buttonCount = () => host.querySelectorAll('button').length;
        const removeButton = () => slot().querySelector('button')!;

        const emptyButtonCount = buttonCount();
        expect(slot().classList.contains('is-reserved')).toBe(false);
        expect(slot().inert).toBe(false);
        expect(removeButton().disabled).toBe(true);
        expect(removeButton().getAttribute('aria-label')).toBe('bookmarks.removeBookmark');
        removeButton().click();
        expect(removals).toHaveLength(0);

        props.selectedDeleteCount = 2;
        await nextTick();

        expect(buttonCount()).toBe(emptyButtonCount);
        expect(removeButton().disabled).toBe(false);
        removeButton().click();
        expect(removals).toHaveLength(1);
    });

    it('keeps Edit bookmarks visible and disabled when bookmarks are read-only', async () => {
        const { host, editToggles } = await mountToolbar({
            editable: false,
            isEditMode: false,
        });
        const editButton = host.querySelector<HTMLButtonElement>('button[aria-label="bookmarks.enterEditMode"]');

        expect(editButton).not.toBeNull();
        expect(editButton?.disabled).toBe(true);
        editButton?.click();
        expect(editToggles).toHaveLength(0);
    });
});
