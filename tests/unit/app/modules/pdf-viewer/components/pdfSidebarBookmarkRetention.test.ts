// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { SIDEBAR } from '@app/constants/pdfLayout';
import type { TPdfSidebarTab } from '@app/modules/pdf-viewer/runtime/contracts/pdfViewerExpose.types';
import PdfSidebar from '@app/modules/pdf-viewer/components/PdfSidebar.vue';
import WorkspaceSidebarHost from '@app/modules/workspace-shell/components/layout/WorkspaceSidebarHost.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: { value: 'en' },
    }),
}));

const outlineLifecycle = {
    mounts: 0,
    unmounts: 0,
};

/**
 * Stands in for PdfOutline with the cheapest possible marker of panel-local
 * state: a value the sidebar never sees, so it can only survive a tab switch
 * if the panel itself is never torn down.
 */
vi.mock('@app/modules/pdf-viewer/components/PdfOutline.vue', async () => {
    const vue = await import('vue');
    const component = vue.defineComponent(() => {
        const panelState = vue.ref('');
        outlineLifecycle.mounts += 1;
        vue.onUnmounted(() => {
            outlineLifecycle.unmounts += 1;
        });
        return () =>
            vue.h('div', { 'data-outline-stub': '' }, [
                vue.h('input', {
                    'data-outline-state': '',
                    value: panelState.value,
                    onInput: (event: Event) => {
                        panelState.value = (event.target as HTMLInputElement).value;
                    },
                }),
            ]);
    });
    return { default: component };
});

function stubPanel(marker: string) {
    const component = defineComponent({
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
                    [slots.header?.(), slots.default?.(), slots.footer?.()],
                ),
    });
    return { default: component };
}

vi.mock('@app/modules/pdf-viewer/components/PdfAnnotationsPanel.vue', () => stubPanel('data-annotations-stub'));
vi.mock('@app/modules/pdf-viewer/components/PdfThumbnails.vue', () => stubPanel('data-thumbnails-stub'));
vi.mock('@app/modules/pdf-viewer/components/PdfPageSelectionBar.vue', () => stubPanel('data-page-selection-stub'));
vi.mock('@app/modules/pdf-viewer/components/PdfSidebarPageNumbering.vue', () => stubPanel('data-page-numbering-stub'));
vi.mock('@app/components/document-viewer/DocumentSearchPanel.vue', () => stubPanel('data-search-stub'));
vi.mock('@app/components/document-viewer/DocumentSidebarPagesPanel.vue', () => stubPanel('data-pages-panel-stub'));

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
                outerScroll: Boolean,
                widthPx: {
                    type: Number,
                    default: undefined,
                },
            },
            emits: ['update:model-value'],
            setup:
                (props, { emit, slots }) =>
                () =>
                    vue.h(
                        'aside',
                        {
                            'data-shell-stub': '',
                            style: props.widthPx === undefined ? undefined : { width: `${props.widthPx}px` },
                        },
                        [
                            (props.tabs as Array<{ value: string }>).map((tab) =>
                                vue.h('button', {
                                    key: tab.value,
                                    type: 'button',
                                    'data-tab': tab.value,
                                    onClick: () => emit('update:model-value', tab.value),
                                }),
                            ),
                            slots.default?.(),
                        ],
                    ),
        }),
    };
});

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    outlineLifecycle.mounts = 0;
    outlineLifecycle.unmounts = 0;
});

async function mountSidebar(
    overrides: {
        activeTab?: TPdfSidebarTab;
        isOpen?: boolean;
        isOverlay?: boolean;
        width?: number;
    } = {},
) {
    const state = reactive({
        activeTab: overrides.activeTab ?? ('thumbnails' as TPdfSidebarTab),
        isOpen: overrides.isOpen ?? true,
        isOverlay: overrides.isOverlay ?? false,
    });
    const annotationToolUpdates: string[] = [];
    const host = document.createElement('div');
    document.body.append(host);
    const renderSidebar = () =>
        h(PdfSidebar, {
            activeTab: state.activeTab,
            availableTabs: ['annotations', 'thumbnails', 'bookmarks', 'search'],
            annotationComments: [],
            annotationCommentsStatus: 'ready',
            annotationKeepActive: false,
            annotationSettings: DEFAULT_ANNOTATION_SETTINGS,
            annotationTool: 'none',
            bookmarkEditMode: false,
            bookmarkItems: [],
            bookmarksDirty: false,
            currentPage: 1,
            currentResultIndex: -1,
            currentResultNavigationId: 0,
            isOpen: state.isOpen,
            isOverlay: state.isOverlay,
            isSearching: false,
            pdfDocument: null,
            pageSource: null,
            searchOptions: {
                matchCase: false,
                useRegex: false,
                wholeWord: false,
            },
            searchQuery: '',
            searchResults: [],
            selectedThumbnailPages: [],
            totalPages: 4,
            ...(overrides.width === undefined ? {} : { width: overrides.width }),
            'onUpdate:activeTab': (value: TPdfSidebarTab) => {
                state.activeTab = value;
            },
            'onUpdate:annotation-tool': (value: string) => {
                annotationToolUpdates.push(value);
            },
        });
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(
                    WorkspaceSidebarHost,
                    {
                        isOverlay: state.isOverlay,
                        isResizingSidebar: false,
                        resizeAriaLabel: 'Resize sidebar',
                        showSidebar: state.isOpen,
                        sidebarContentWidth: overrides.width ?? SIDEBAR.DEFAULT_WIDTH,
                        sidebarMaxWidth: SIDEBAR.MAX_WIDTH,
                        sidebarWrapperStyle: { width: `${(overrides.width ?? SIDEBAR.DEFAULT_WIDTH) + SIDEBAR.RESIZER_WIDTH}px` },
                    },
                    { sidebar: renderSidebar },
                ),
        }),
    );
    app.component('AppButton', { setup: () => () => h('button') });
    app.mount(host);
    await nextTick();
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    async function selectTab(tab: TPdfSidebarTab) {
        host.querySelector<HTMLElement>(`[data-tab="${tab}"]`)?.click();
        await nextTick();
        await nextTick();
    }

    return {
        annotationToolUpdates,
        host,
        selectTab,
        state,
        unmount,
    };
}

function outlinePanel(host: HTMLElement) {
    return host.querySelector<HTMLElement>('[data-outline-stub]');
}

describe('PdfSidebar bookmark panel retention', () => {
    it('keeps panel-local bookmark state across tab switches', async () => {
        const { host, selectTab } = await mountSidebar();

        await selectTab('bookmarks');
        expect(outlineLifecycle.mounts).toBe(1);
        const panelState = host.querySelector<HTMLInputElement>('[data-outline-state]')!;
        panelState.value = 'chapter three';
        panelState.dispatchEvent(new Event('input'));
        await nextTick();

        await selectTab('thumbnails');
        expect(outlineLifecycle.unmounts).toBe(0);
        expect(outlinePanel(host)?.style.display).toBe('none');

        await selectTab('bookmarks');
        expect(outlineLifecycle.mounts).toBe(1);
        expect(outlinePanel(host)?.style.display).not.toBe('none');
        expect(host.querySelector<HTMLInputElement>('[data-outline-state]')?.value).toBe('chapter three');
    });
    it('mounts page selection actions below the thumbnail rail so selecting never shifts thumbnails', async () => {
        const { host } = await mountSidebar();

        const thumbnails = host.querySelector('[data-thumbnails-stub]')!;
        const selectionActions = host.querySelector('[data-page-selection-stub]')!;

        expect(thumbnails.compareDocumentPosition(selectionActions) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    });
    it('keeps the active annotation tool when an overlay sidebar dismisses, while docked close and tab leave reset it', async () => {
        const overlay = await mountSidebar({
            activeTab: 'annotations',
            isOpen: true,
            isOverlay: true,
        });
        overlay.state.isOpen = false;
        await nextTick();
        await nextTick();
        expect(overlay.annotationToolUpdates).toEqual([]);

        overlay.state.isOpen = true;
        await nextTick();
        await overlay.selectTab('thumbnails');
        expect(overlay.annotationToolUpdates).toEqual(['none']);

        const docked = await mountSidebar({
            activeTab: 'annotations',
            isOpen: true,
            isOverlay: false,
        });
        docked.state.isOpen = false;
        await nextTick();
        await nextTick();
        expect(docked.annotationToolUpdates).toEqual(['none']);
    });
});
