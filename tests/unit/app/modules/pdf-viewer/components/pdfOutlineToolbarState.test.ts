import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { requirePageIndex } from '@contracts/pageNumbers';
import { requireDocumentRef } from '@contracts/documentRef';
// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import type { PDFDocumentProxy } from 'pdfjs-dist';
import PdfOutline from '@app/modules/pdf-viewer/components/PdfOutline.vue';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { cast } from '@tests/helpers/cast';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, parameters?: Record<string, string | number>) =>
            parameters ? `${key} ${Object.values(parameters).join(' ')} retained read-only` : key,
    }),
}));

function stub(marker: string) {
    return {
        default: defineComponent({
            inheritAttrs: false,
            setup:
                (_props, { attrs }) =>
                () =>
                    h('div', {
                        ...attrs,
                        [marker]: '',
                    }),
        }),
    };
}

let readOutline: (documentRef: string) => Promise<IPdfBookmarkEntry[]> = async () => [];
vi.mock('@app/utils/platformDocuments', () => ({
    getPageOpsCapability: () => ({ readOutline: (documentRef: string) => readOutline(documentRef) }),
}));
vi.mock('@app/components/AppSpinner.vue', () => stub('data-spinner-stub'));
vi.mock('@app/components/document-viewer/DocumentBookmarkToolbar.vue', () => stub('data-bookmark-toolbar-stub'));
vi.mock('@app/components/document-viewer/DocumentBookmarkTree.vue', () => ({
    default: defineComponent({
        props: {
            items: {
                type: Array,
                required: true,
            },
        },
        setup: (props) => () =>
            h('div', {
                'data-bookmark-tree-stub': '',
                'data-item-count': String(props.items.length),
                'data-first-title': (props.items[0] as { title?: string } | undefined)?.title,
            }),
    }),
}));
vi.mock('@app/components/document-viewer/DocumentPanelEmptyState.vue', () => stub('data-empty-state-stub'));
vi.mock('@app/modules/pdf-viewer/components/PdfOutlineContextMenu.vue', () => stub('data-context-menu-stub'));
const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

function createPdfDocument(getDestination: () => Promise<unknown[] | null> = async () => null) {
    return cast<PDFDocumentProxy>({
        _transport: {},
        getDestination,
    });
}

async function mountOutline(readDocumentOutline: () => Promise<IPdfBookmarkEntry[]>, getDestination?: () => Promise<unknown[] | null>) {
    readOutline = readDocumentOutline;
    const host = document.createElement('div');
    document.body.append(host);
    const editModeUpdates: boolean[] = [];
    const bookmarkChanges: unknown[] = [];
    const viewProps = reactive({
        // The document has not read its bookmarks yet: the outline reads its own.
        bookmarkItems: undefined as IPdfBookmarkEntry[] | undefined,
        bookmarksDirty: false,
        currentPage: 1,
        isEditMode: false,
        pdfDocument: createPdfDocument(getDestination),
        documentRef: requireDocumentRef('/working/outline.pdf'),
    });
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(PdfOutline, {
                    ...viewProps,
                    'onUpdate:isEditMode': (value: boolean) => editModeUpdates.push(value),
                    'onBookmarks-change': (value: unknown) => bookmarkChanges.push(value),
                }),
        }),
    );
    app.component('AppButton', defineComponent({ setup: () => () => h('button') }));
    app.mount(host);
    await nextTick();

    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    async function settle() {
        await nextTick();
        await new Promise((resolve) => setTimeout(resolve, 0));
        await nextTick();
    }

    return {
        applyExternalBookmarks(items: IPdfBookmarkEntry[]) {
            viewProps.bookmarkItems = items;
            viewProps.bookmarksDirty = true;
        },
        editModeUpdates,
        bookmarkChanges,
        host,
        setEditMode(value: boolean) {
            viewProps.isEditMode = value;
        },
        settle,
        unmount,
    };
}

function createDeepBookmarkEntries(depth: number) {
    const root: IPdfBookmarkEntry = {
        title: 'Bookmark 0',
        pageIndex: requirePageIndex(0),
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items: [],
    };
    let child: IPdfBookmarkEntry | undefined;
    for (let index = depth - 1; index >= 0; index -= 1) {
        const entry: IPdfBookmarkEntry = {
            title: `Bookmark ${index}`,
            pageIndex: requirePageIndex(index),
            namedDest: null,
            bold: false,
            italic: false,
            color: null,
            items: child ? [child] : [],
        };
        child = entry;
    }
    return child ? [child] : [root];
}

describe('PdfOutline bookmark toolbar state', () => {
    it('surfaces a typed persistence refusal when native bookmark depth is exceeded', async () => {
        const outline = await mountOutline(() => Promise.resolve([]));
        await outline.settle();
        outline.applyExternalBookmarks(createDeepBookmarkEntries(65));

        await outline.settle();

        const refusal = outline.host.querySelector('[data-bookmark-persistence-refusal]');
        expect(refusal).not.toBeNull();
        expect(refusal?.getAttribute('data-bookmark-persistence-reason')).toBe('depth');
        expect(refusal?.textContent).toContain('64');
        expect(refusal?.textContent).toMatch(/read-only|readonly/iu);
    });

    it('does not publish an empty baseline when reading the outline fails', async () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        const outline = await mountOutline(() => Promise.reject(new Error('read failed')));
        await outline.settle();
        expect(outline.bookmarkChanges).toEqual([]);
    });
});
