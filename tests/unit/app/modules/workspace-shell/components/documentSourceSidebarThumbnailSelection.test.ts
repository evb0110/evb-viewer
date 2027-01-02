// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent, h, nextTick, shallowRef } from 'vue';
import type { PropType } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IDocumentBookmarkTreeItem } from '@app/modules/document-viewer/bookmarks/documentBookmarks';
import type { IDocumentPageSource, IDocumentRenderLease } from '@app/modules/document-viewer/public/pageSource';
import type { TDocumentSidebarTab } from '@app/modules/document-viewer/sidebar/documentSidebarTabs';
import type { IDocumentThumbnailCommittedState } from '@app/modules/document-viewer/thumbnails/createDocumentThumbnailScheduler';
import type { IDocumentThumbnailVirtualItem } from '@app/modules/document-viewer/thumbnails/useDocumentThumbnailController';
import DocumentSourceSidebar from '@app/modules/workspace-shell/components/DocumentSourceSidebar.vue';
import {
    createDocumentSearchSessionDouble,
    mountDocumentSidebarHost,
    unmountDocumentSidebarHosts,
} from '@tests/helpers/document-viewer/documentSourceSidebarHarness';

/**
 * The sidebar sits between the shared thumbnail rail and whoever owns
 * navigation, and it is the only place that can hand the user's own click
 * onward. A consumer that wants ctrl/shift multi-select has to read those
 * modifiers off the real event; a consumer that only navigates keeps ignoring
 * the second argument, which is why bookmark rows still navigate without one.
 *
 * The rail's controller is a double so the scenario is about the click path
 * rather than about rendering, but every component and emit between the row
 * and the consumer is the real one.
 */
const controller = vi.hoisted(() => ({
    contentHeight: '400px',
    handlePointerDown: () => {},
    handleScroll: () => {},
    handleWheel: () => {},
    renderErrors: new Set<number>(),
    retryRender: vi.fn(),
    states: new Map<number, IDocumentThumbnailCommittedState>(),
    virtualItems: [] as IDocumentThumbnailVirtualItem[],
}));

vi.mock('@app/modules/document-viewer/thumbnails/useDocumentThumbnailController', () => ({
    useDocumentThumbnailController: () => controller,
}));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: { value: 'en' },
    }),
}));

function stub(marker: string) {
    return {
        default: defineComponent({
            inheritAttrs: false,
            setup:
                (_props, { attrs, slots }) =>
                () =>
                    h(
                        'div',
                        {
                            ...attrs,
                            [marker]: '',
                        },
                        slots.default?.(),
                    ),
        }),
    };
}

vi.mock('@app/modules/pdf-viewer/public/component-exports/pdfSidebar', () => ({
    PdfOutlineContextMenu: defineComponent({
        props: {
            visible: { type: Boolean, default: false },
            disabled: { type: Boolean, default: false },
            bookmark: { type: Object as PropType<{ id: string } | null>, default: null },
        },
        setup: (props) => () =>
            h('div', {
                'data-outline-context-menu-stub': '',
                'data-visible': String(props.visible),
                'data-disabled': String(props.disabled),
                'data-bookmark-id': props.bookmark?.id ?? '',
            }),
    }),
    PdfSidebarPageNumbering: defineComponent({
        props: {
            isDjvuMode: { type: Boolean, default: false },
            totalPages: { type: Number, default: 0 },
        },
        setup: (props) => () =>
            h('div', {
                'data-page-numbering-stub': '',
                'data-djvu': String(props.isDjvuMode),
                'data-total-pages': String(props.totalPages),
            }),
    }),
}));
vi.mock('@app/components/document-viewer/DocumentBookmarkToolbar.vue', () => stub('data-bookmark-toolbar-stub'));
// The real tree virtualizes against a measured container, which a jsdom-style
// environment reports as zero-height; the rows it would render are stood in
// for here so the activation path stays reachable.
vi.mock('@app/components/document-viewer/DocumentBookmarkTree.vue', async () => {
    const vue = await import('vue');
    return {
        default: vue.defineComponent({
            props: {
                items: {
                    type: Array as PropType<IDocumentBookmarkTreeItem[]>,
                    required: true,
                },
                contextMenu: {
                    type: Boolean,
                    default: false,
                },
            },
            emits: ['activate', 'open-actions'],
            setup:
                (props, { emit }) =>
                () =>
                    vue.h(
                        'div',
                        { 'data-context-menu': String(props.contextMenu) },
                        props.items.map((item) =>
                            vue.h(
                                'button',
                                {
                                    'data-bookmark-row': item.id,
                                    onClick: (event: MouseEvent) => emit('activate', item.id, event),
                                    onContextmenu: (event: MouseEvent) => {
                                        event.preventDefault();
                                        emit('open-actions', { id: item.id, x: 12, y: 24 });
                                    },
                                },
                                item.title,
                            ),
                        ),
                    ),
        }),
    };
});
vi.mock('@app/components/document-viewer/DocumentSearchPanel.vue', () => stub('data-search-stub'));
vi.mock('@app/components/sidebar/AppSidebarShell.vue', async () => {
    const vue = await import('vue');
    return {
        default: vue.defineComponent({
            props: {
                modelValue: {
                    type: String,
                    required: true,
                },
                tabs: {
                    type: Array,
                    required: true,
                },
            },
            emits: ['update:model-value'],
            setup:
                (_props, { slots }) =>
                () =>
                    vue.h('aside', { 'data-shell-stub': '' }, slots.default?.()),
        }),
    };
});

function createSurfaceLease(): IDocumentRenderLease {
    return {
        widthPx: 180,
        heightPx: 252,
        bytes: 126_000,
        surface: document.createElement('canvas'),
        release: vi.fn(),
    };
}

function createSource(): IDocumentPageSource {
    return {
        kind: 'djvu',
        documentRef: requireDocumentRef('/tmp/test.djvu'),
        pageCount: 4,
        outlineProvider: {
            getOutline: () =>
                Promise.resolve([
                    {
                        title: 'Part two',
                        pageNumber: 2,
                        children: [],
                    },
                ]),
        },
        thumbnailProvider: { renderThumbnail: vi.fn(async () => createSurfaceLease()) },
        getPageMetrics: vi.fn(async () => ({
            widthPoints: 500,
            heightPoints: 700,
            rotation: 0 as const,
        })),
        renderPage: vi.fn(async () => createSurfaceLease()),
        dispose: vi.fn(),
    };
}

class ResizeObserverStub implements ResizeObserver {
    observe() {}
    unobserve() {}
    disconnect() {}
}

const originalResizeObserver = globalThis.ResizeObserver;

beforeEach(() => {
    globalThis.ResizeObserver = ResizeObserverStub;
    controller.renderErrors.clear();
    controller.retryRender.mockClear();
    controller.states.clear();
    controller.virtualItems.length = 0;
    for (const pageNumber of [1, 2, 3]) {
        controller.virtualItems.push({
            aspectRatio: '5 / 7',
            height: 200,
            pageNumber,
            top: (pageNumber - 1) * 200,
        });
    }
});

afterEach(() => {
    unmountDocumentSidebarHosts();
    globalThis.ResizeObserver = originalResizeObserver;
    document.body.innerHTML = '';
});

interface INavigation {
    event: MouseEvent | undefined;
    pageNumber: number;
}

async function mountSidebar(tab: TDocumentSidebarTab) {
    const activeTab = shallowRef<TDocumentSidebarTab>(tab);
    const navigations: INavigation[] = [];
    const pageContextMenus: Array<{ clickedPage: number; pages: number[] }> = [];
    const mountedHost = await mountDocumentSidebarHost(
        () =>
            h(DocumentSourceSidebar, {
                activeTab: activeTab.value,
                availableTabs: ['thumbnails', 'bookmarks'],
                currentPage: 1,
                searchSession: createDocumentSearchSessionDouble(),
                source: createSource(),
                'onUpdate:activeTab': (value: TDocumentSidebarTab) => {
                    activeTab.value = value;
                },
                onGoToPage: (pageNumber: number, event?: MouseEvent) =>
                    navigations.push({
                        event,
                        pageNumber,
                    }),
                'onPage-context-menu': (payload: { clickedPage: number; pages: number[] }) => pageContextMenus.push(payload),
            }),
        (app) => {
            app.component(
                'AppIcon',
                defineComponent({
                    props: {
                        name: {
                            type: String,
                            required: true,
                        },
                    },
                    setup: (props) => () => h('span', { 'data-icon': props.name }),
                }),
            );
        },
    );
    return {
        host: mountedHost.host,
        navigations,
        pageContextMenus,
        unmount: mountedHost.unmount,
    };
}

function clickRow(host: HTMLElement, pageNumber: number, init: MouseEventInit) {
    const row = host.querySelector<HTMLElement>(`[data-thumbnail-page="${String(pageNumber)}"]`);
    if (!row) {
        throw new Error(`thumbnail row ${String(pageNumber)} is not rendered`);
    }
    const event = new MouseEvent('click', {
        bubbles: true,
        ...init,
    });
    row.dispatchEvent(event);
    return event;
}

describe('DocumentSourceSidebar thumbnail selection', () => {
    it('forwards the ctrl-click that selected a thumbnail row', async () => {
        const sidebar = await mountSidebar('thumbnails');

        const click = clickRow(sidebar.host, 2, { ctrlKey: true });

        expect(sidebar.navigations).toHaveLength(1);
        expect(sidebar.navigations[0]?.pageNumber).toBe(2);
        expect(sidebar.navigations[0]?.event).toBe(click);
        expect(sidebar.navigations[0]?.event?.ctrlKey).toBe(true);
    });

    it('navigates from a bookmark row without claiming a selection event', async () => {
        const sidebar = await mountSidebar('bookmarks');

        const row = sidebar.host.querySelector<HTMLElement>('[data-bookmark-row]');
        row?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        await nextTick();

        expect(sidebar.navigations).toEqual([
            {
                event: undefined,
                pageNumber: 2,
            },
        ]);
    });

    it('keeps Number Pages disabled in the DjVu pages footer and opens page and bookmark menus', async () => {
        const pagesSidebar = await mountSidebar('thumbnails');
        const numbering = pagesSidebar.host.querySelector<HTMLElement>('[data-page-numbering-stub]');
        expect(numbering?.dataset.djvu).toBe('true');
        expect(numbering?.dataset.totalPages).toBe('4');

        const thumb = pagesSidebar.host.querySelector<HTMLElement>('[data-thumbnail-page="2"]')!;
        const contextEvent = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 25, clientY: 35 });
        thumb.dispatchEvent(contextEvent);
        expect(contextEvent.defaultPrevented).toBe(true);
        expect(pagesSidebar.pageContextMenus).toEqual([expect.objectContaining({ clickedPage: 2, pages: [2] })]);

        const bookmarksSidebar = await mountSidebar('bookmarks');
        const row = bookmarksSidebar.host.querySelector<HTMLElement>('[data-bookmark-row]')!;
        row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
        await nextTick();

        const menu = bookmarksSidebar.host.querySelector<HTMLElement>('[data-outline-context-menu-stub]');
        expect(menu?.dataset.visible).toBe('true');
        expect(menu?.dataset.disabled).toBe('true');
        expect(menu?.dataset.bookmarkId).toBe(row.dataset.bookmarkRow);
    });
});
