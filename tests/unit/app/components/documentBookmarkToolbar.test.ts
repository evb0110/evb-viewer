// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import DocumentBookmarkToolbar from '@app/components/document-viewer/DocumentBookmarkToolbar.vue';
import DocumentBookmarkTreeItem from '@app/components/document-viewer/DocumentBookmarkTreeItem.vue';
import PdfOutlineContextMenu from '@app/modules/pdf-viewer/components/PdfOutlineContextMenu.vue';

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

describe('read-only bookmark context menu', () => {
    it('opens bookmark actions on right-click and Shift+F10 when contextMenu is enabled', async () => {
        const opened: unknown[] = [];
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(() =>
            h(DocumentBookmarkTreeItem, {
                item: {
                    id: 'bm-1',
                    title: 'Chapter 1',
                    pageNumber: 1,
                    children: [],
                },
                depth: 0,
                isExpanded: false,
                isActive: false,
                contextMenu: true,
                'onOpen-actions': (payload: unknown) => opened.push(payload),
            }),
        );
        app.component('AppTooltip', PassThrough);
        app.component('AppIcon', { render: () => h('span') });
        app.mount(host);
        await nextTick();
        activeUnmounts.add(() => {
            app.unmount();
            host.remove();
        });

        const row = host.querySelector<HTMLElement>('[data-bookmark-id="bm-1"]')!;
        const contextEvent = new MouseEvent('contextmenu', {
            bubbles: true,
            cancelable: true,
            clientX: 40,
            clientY: 60,
        });
        row.dispatchEvent(contextEvent);
        expect(contextEvent.defaultPrevented).toBe(true);

        const keyEvent = new KeyboardEvent('keydown', {
            key: 'F10',
            shiftKey: true,
            bubbles: true,
            cancelable: true,
        });
        row.dispatchEvent(keyEvent);
        expect(keyEvent.defaultPrevented).toBe(true);
        expect(opened).toHaveLength(2);
    });

    it('renders every PdfOutlineContextMenu control disabled when read-only', async () => {
        const actions: string[] = [];
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(() =>
            h(PdfOutlineContextMenu, {
                visible: true,
                x: 10,
                y: 20,
                bookmark: { id: 'bm-1' },
                disabled: true,
                onEdit: () => actions.push('edit'),
                onRemove: () => actions.push('remove'),
                'onToggle-bold': () => actions.push('bold'),
                'onSet-color': () => actions.push('color'),
            }),
        );
        app.component('AppIcon', { render: () => h('span') });
        app.mount(host);
        await nextTick();
        activeUnmounts.add(() => {
            app.unmount();
            host.remove();
        });

        const buttons = Array.from(host.querySelectorAll<HTMLButtonElement>('button'));
        expect(buttons.length).toBeGreaterThanOrEqual(8);
        expect(buttons.every((button) => button.disabled)).toBe(true);
        for (const button of buttons) {
            button.click();
        }
        expect(actions).toEqual([]);
    });
});
