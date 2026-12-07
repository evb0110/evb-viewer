// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import {afterEach, describe, expect, it, vi} from 'vitest';
import {createApp, defineComponent, h, nextTick, type PropType} from 'vue';
import type {PDFDocumentProxy} from 'pdfjs-dist';
import {requireDocumentRef} from '@contracts/documentRef';
import {requirePageIndex} from '@contracts/pageNumbers';
import type {IPdfBookmarkEntry} from '@contracts/pdfBookmarkEntry';
import {
    getDocumentBookmarkVisibleRows,
    type IDocumentBookmarkTreeItem,
    type TDocumentBookmarkDisplayMode,
} from '@app/modules/document-viewer/bookmarks/documentBookmarks';
import PdfOutline from '@app/modules/pdf-viewer/components/PdfOutline.vue';
import {cast} from '@tests/helpers/cast';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({t: (key: string) => key}),
}));

let outlineEntries: IPdfBookmarkEntry[] = [];
vi.mock('@app/utils/platformDocuments', () => ({getPageOpsCapability: () => ({readOutline: async () => outlineEntries})}));
vi.mock('@app/components/AppSpinner.vue', () => ({default: defineComponent(() => () => h('div'))}));
vi.mock('@app/components/document-viewer/DocumentPanelEmptyState.vue', () => ({default: defineComponent(() => () => h('div'))}));
vi.mock('@app/modules/pdf-viewer/components/PdfOutlineContextMenu.vue', () => ({default: defineComponent(() => () => h('div'))}));
vi.mock('@app/components/document-viewer/DocumentBookmarkToolbar.vue', () => ({
    default: defineComponent({
        emits: ['set-display-mode'],
        setup:
            (_props, {emit}) =>
            () =>
                h('button', {
                    type: 'button',
                    'data-expand-all': '',
                    onClick: () => emit('set-display-mode', 'all-expanded'),
                }),
    }),
}));
/** Renders exactly the rows the real tree would show, each with its toggle. */
vi.mock('@app/components/document-viewer/DocumentBookmarkTree.vue', () => ({
    default: defineComponent({
        props: {
            items: {
                type: Array as PropType<IDocumentBookmarkTreeItem[]>,
                required: true,
            },
            displayMode: {
                type: String as PropType<TDocumentBookmarkDisplayMode>,
                required: true,
            },
            expandedIds: {
                type: Object as PropType<ReadonlySet<string>>,
                required: true,
            },
            activePathIds: {
                type: Object as PropType<ReadonlySet<string>>,
                required: true,
            },
        },
        emits: ['toggle-expand'],
        setup:
            (props, {emit}) =>
            () =>
                h(
                    'ul',
                    getDocumentBookmarkVisibleRows(props.items, props).map((row) =>
                        h('li', {'data-row': row.item.title}, [
                            h('button', {
                                type: 'button',
                                'data-toggle': row.item.title,
                                onClick: () => emit('toggle-expand', row.item.id),
                            }),
                        ]),
                    ),
                ),
    }),
}));

function entry(title: string, pageIndex: number, items: IPdfBookmarkEntry[] = []): IPdfBookmarkEntry {
    return {
        title,
        pageIndex: requirePageIndex(pageIndex),
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items,
    };
}

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

describe('PdfOutline branch expansion', () => {
    it('collapses only the clicked branch after Expand all', async () => {
        outlineEntries = [entry('Part 1', 0, [entry('Chapter 1', 0)]), entry('Part 2', 2, [entry('Chapter 2', 2)])];
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(() =>
            h(PdfOutline, {
                currentPage: 1,
                isEditMode: false,
                pdfDocument: cast<PDFDocumentProxy>({
                    _transport: {},
                    getDestination: async () => null,
                }),
                documentRef: requireDocumentRef('/working/outline.pdf'),
            }),
        );
        app.component(
            'UButton',
            defineComponent(() => () => h('button')),
        );
        app.mount(host);
        activeUnmounts.add(() => {
            app.unmount();
            host.remove();
        });
        // The outline reads asynchronously; its rows render once it settles.
        await vi.waitFor(() => expect(host.querySelector('[data-row]')).not.toBeNull());

        host.querySelector<HTMLElement>('[data-expand-all]')!.click();
        await nextTick();
        host.querySelector<HTMLElement>('[data-toggle="Part 2"]')!.click();
        await nextTick();

        const rows = Array.from(host.querySelectorAll('[data-row]'), (row) => row.getAttribute('data-row'));
        expect(rows).toEqual(['Part 1', 'Chapter 1', 'Part 2']);
    });
});
