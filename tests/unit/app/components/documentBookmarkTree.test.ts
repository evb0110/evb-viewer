// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import type { IDocumentBookmarkTreeItem, TDocumentBookmarkDisplayMode } from '@app/modules/document-viewer/bookmarks/documentBookmarks';
import DocumentBookmarkTree from '@app/components/document-viewer/DocumentBookmarkTree.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

const IconStub = defineComponent({
    props: {
        name: {
            type: String,
            required: true,
        },
    },
    setup: (props) => () => h('i', { 'data-icon': props.name }),
});

interface IBookmarkTreeHarnessState {
    items: IDocumentBookmarkTreeItem[];
    activeId: string | null;
    displayMode: TDocumentBookmarkDisplayMode;
    expandedIds: ReadonlySet<string>;
    activePathIds: ReadonlySet<string>;
}

function bookmark(id: string, children: IDocumentBookmarkTreeItem[] = []): IDocumentBookmarkTreeItem {
    return {
        id,
        title: `Bookmark ${id}`,
        pageNumber: null,
        children,
    };
}

function harnessState(overrides: Partial<IBookmarkTreeHarnessState> = {}) {
    return reactive<IBookmarkTreeHarnessState>({
        items: [bookmark('a', [bookmark('a1', [bookmark('a2')]), bookmark('a3')]), bookmark('b')],
        activeId: null,
        displayMode: 'all-expanded',
        expandedIds: new Set<string>(),
        activePathIds: new Set<string>(),
        ...overrides,
    });
}

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

async function mountTree(state: IBookmarkTreeHarnessState) {
    const events: Array<{
        name: 'activate' | 'toggle-expand';
        id: string;
    }> = [];
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(DocumentBookmarkTree, {
                    items: state.items,
                    activeId: state.activeId,
                    displayMode: state.displayMode,
                    expandedIds: state.expandedIds,
                    activePathIds: state.activePathIds,
                    onActivate: (id: string) =>
                        events.push({
                            name: 'activate',
                            id,
                        }),
                    onToggleExpand: (id: string) =>
                        events.push({
                            name: 'toggle-expand',
                            id,
                        }),
                }),
        }),
    );
    app.component('AppIcon', IconStub);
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
    app.mount(host);
    // The row window reads its container once the ref binds, in a pre-flush
    // watch, so rows exist only after a tick.
    await nextTick();
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return {
        host,
        events,
        unmount,
    };
}

function renderedIds(host: HTMLElement) {
    return [...host.querySelectorAll<HTMLElement>('[data-bookmark-id]')].map((row) => row.dataset.bookmarkId);
}

// The row height the tree falls back to when no stylesheet lays its measure out.
const ROW_HEIGHT_PX = 42;

/** A DOM environment lays nothing out, so give the list a viewport `rows` rows tall. */
async function sizeViewport(host: HTMLElement, rows: number, scrollTop = 0) {
    const list = host.querySelector<HTMLElement>('.document-bookmark-tree__list');
    expect(list).not.toBeNull();
    Object.defineProperty(list!, 'clientHeight', {
        configurable: true,
        value: rows * ROW_HEIGHT_PX,
    });
    list!.scrollTop = scrollTop;
    list!.dispatchEvent(new Event('scroll'));
    await nextTick();
    return list!;
}

function press(target: HTMLElement, key: string) {
    target.dispatchEvent(
        new KeyboardEvent('keydown', {
            bubbles: true,
            cancelable: true,
            key,
        }),
    );
}

function row(host: HTMLElement, id: string) {
    const found = host.querySelector<HTMLElement>(`[data-bookmark-id="${id}"]`);
    expect(found).not.toBeNull();
    return found!;
}

describe('DocumentBookmarkTree', () => {
    it('collapses children behind expandedIds in top-level mode and follows toggles', async () => {
        const state = harnessState({ displayMode: 'top-level' });
        const { host } = await mountTree(state);
        expect(renderedIds(host)).toEqual(['a', 'b']);
        state.expandedIds = new Set(['a']);
        await nextTick();
        expect(renderedIds(host)).toEqual(['a', 'a1', 'a3', 'b']);
    });

    it('emits activate on row click and toggle-expand without activate on the caret', async () => {
        const state = harnessState({
            displayMode: 'top-level',
            expandedIds: new Set(['a']),
        });
        const { host, events } = await mountTree(state);
        row(host, 'a3').click();
        expect(events).toEqual([
            {
                name: 'activate',
                id: 'a3',
            },
        ]);
        const toggle = row(host, 'a').querySelector<HTMLElement>('.document-bookmark-item__toggle');
        expect(toggle).not.toBeNull();
        toggle!.click();
        expect(events).toEqual([
            {
                name: 'activate',
                id: 'a3',
            },
            {
                name: 'toggle-expand',
                id: 'a',
            },
        ]);
    });

    it('reveals the nearest visible ancestor when collapsed ancestors hide the active row', async () => {
        const state = harnessState({
            displayMode: 'top-level',
            expandedIds: new Set(['a']),
            activePathIds: new Set(['a', 'a1', 'a2']),
        });
        const { host } = await mountTree(state);
        // Two rows tall, scrolled to the last rows `a3` and `b`.
        const list = await sizeViewport(host, 2, 2 * ROW_HEIGHT_PX);

        state.activeId = 'a2';
        await nextTick();
        await nextTick();

        expect(renderedIds(host)).not.toContain('a2');
        // `a1` is row 1: the least scroll that shows it puts it at the top.
        expect(list.scrollTop).toBe(ROW_HEIGHT_PX);
    });

    it('keeps the scroll position when the revealed row is already in view', async () => {
        const state = harnessState({ displayMode: 'all-expanded' });
        const { host } = await mountTree(state);
        const list = await sizeViewport(host, 3, ROW_HEIGHT_PX);

        // Rows a, a1, a2, a3, b: `a2` is row 2, inside rows 1..3.
        state.activeId = 'a2';
        state.activePathIds = new Set(['a', 'a1', 'a2']);
        await nextTick();
        await nextTick();

        expect(list.scrollTop).toBe(ROW_HEIGHT_PX);
    });

    it('scrolls arrow-key focus into view one row at a time and jumps with End and Home', async () => {
        const items = Array.from({ length: 200 }, (_, index) => bookmark(`row-${index}`));
        const state = harnessState({ items, displayMode: 'all-expanded' });
        const { host } = await mountTree(state);
        const list = await sizeViewport(host, 4);

        row(host, 'row-3').focus();
        press(row(host, 'row-3'), 'ArrowDown');
        await nextTick();
        await nextTick();
        expect(document.activeElement).toBe(row(host, 'row-4'));
        // Row 4 sits just below a four-row viewport: scroll by exactly one row.
        expect(list.scrollTop).toBe(ROW_HEIGHT_PX);

        press(row(host, 'row-4'), 'End');
        await nextTick();
        await nextTick();
        expect(document.activeElement).toBe(row(host, 'row-199'));
        expect(list.scrollTop).toBe(196 * ROW_HEIGHT_PX);
        expect(renderedIds(host)).not.toContain('row-4');

        press(row(host, 'row-199'), 'Home');
        await nextTick();
        await nextTick();
        expect(document.activeElement).toBe(row(host, 'row-0'));
        expect(list.scrollTop).toBe(0);
    });
});
