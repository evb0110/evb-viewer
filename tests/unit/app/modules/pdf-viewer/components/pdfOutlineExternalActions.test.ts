// @vitest-environment happy-dom

import type {IPdfBookmarkAction, IPdfBookmarkEntry} from '@contracts/pdfBookmarkEntry';
import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';
import type {IPdfDocument} from '@app/types/pdfDocument';
import type {IDocumentBookmarkTreeItem} from '@app/modules/document-viewer/bookmarks/documentBookmarks';
import {afterEach, describe, expect, it, vi} from 'vitest';
import type {PropType} from 'vue';
import {createApp, defineComponent, h, nextTick} from 'vue';
import PdfOutline from '@app/modules/pdf-viewer/components/PdfOutline.vue';
import {requireDocumentRef} from '@contracts/documentRef';
import {cast} from '@tests/helpers/cast';

const mocks = vi.hoisted(() => ({
    openExternal: vi.fn(async (_url: string) => undefined),
}));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, unknown>) => (params?.target ? `${key}:${String(params.target)}` : key),
    }),
}));

vi.mock('@app/utils/getShellCapability', () => ({
    getShellCapability: () => ({
        openExternal: mocks.openExternal,
    }),
}));

interface ITreeStubState {
    items: readonly IDocumentBookmarkTreeItem[];
    activate: (id: string, event?: MouseEvent | KeyboardEvent) => void;
}

const treeStub: ITreeStubState = {
    items: [],
    activate: () => undefined,
};

vi.mock('@app/components/document-viewer/DocumentBookmarkTree.vue', async () => {
    const vue = await import('vue');
    return {
        default: vue.defineComponent({
            props: {
                items: {
                    type: Array as PropType<IDocumentBookmarkTreeItem[]>,
                    required: true,
                },
            },
            emits: ['activate'],
            setup: (props, {emit}) => {
                vue.watchEffect(() => {
                    treeStub.items = props.items;
                });
                treeStub.activate = (id: string, event?: MouseEvent | KeyboardEvent) => emit('activate', id, event);
                return () => vue.h('div', {'data-tree-stub': ''});
            },
        }),
    };
});

function stubComponent(marker: string) {
    const component = defineComponent({
        inheritAttrs: false,
        setup: () => () => h('div', {[marker]: ''}),
    });
    return {default: component};
}

let documentOutline: IPdfBookmarkEntry[] = [];
vi.mock('@app/utils/platformDocuments', () => ({getPageOpsCapability: () => ({readOutline: async () => documentOutline})}));
vi.mock('@app/components/document-viewer/DocumentBookmarkToolbar.vue', () => stubComponent('data-toolbar-stub'));
vi.mock('@app/components/document-viewer/DocumentPanelEmptyState.vue', () => stubComponent('data-empty-stub'));
vi.mock('@app/components/AppSpinner.vue', () => stubComponent('data-spinner-stub'));
vi.mock('@app/modules/pdf-viewer/components/PdfOutlineContextMenu.vue', () => stubComponent('data-context-menu-stub'));

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    mocks.openExternal.mockClear();
    documentOutline = [];
    treeStub.items = [];
});

function asciiBytes(value: string) {
    return Array.from(new TextEncoder().encode(value));
}

function createActionBookmark(title: string, originalAction: IPdfBookmarkAction): IPdfBookmarkEntry {
    return {
        title,
        pageIndex: null,
        pageYRatio: null,
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items: [],
        originalAction,
    };
}

async function mountOutline(entries: IPdfBookmarkEntry[], options: {isEditMode?: boolean} = {}) {
    documentOutline = entries;
    const goToPage = vi.fn();
    const container = document.createElement('div');
    document.body.append(container);
    const pdfDocument = cast<IPdfDocument>({
        numPages: 1,
        loadingTask: {destroy: vi.fn(async () => undefined)},
        getPage: vi.fn(),
        getPageLabels: vi.fn(async () => null),
        getDestination: vi.fn(async () => null),
        getPageIndex: vi.fn(async () => 0),
        cleanup: vi.fn(async () => undefined),
    });

    const app = createApp({
        render: () =>
            h(PdfOutline, {
                pdfDocument,
                documentRef: requireDocumentRef('/tmp/destinations.pdf'),
                currentPage: 1,
                isEditMode: options.isEditMode ?? false,
                onGoToPage: goToPage,
            }),
    });
    app.component('UButton', stubComponent('data-u-button-stub').default);
    app.mount(container);
    const unmount = () => {
        app.unmount();
        container.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    for (let attempt = 0; attempt < 20 && treeStub.items.length !== entries.length; attempt += 1) {
        await nextTick();
        await Promise.resolve();
    }
    return {goToPage};
}

describe('PdfOutline external bookmark actions', () => {
    it('exposes destination tooltips and opens allowed URI actions on click or keyboard activation', async () => {
        const {goToPage} = await mountOutline([
            createActionBookmark('HTTPS Link', {
                dict: [
                    ['S', {name: 'URI'}],
                    ['URI', {literal: asciiBytes('https://example.org/reference')}],
                ],
            }),
            createActionBookmark('Mail Link', {
                dict: [
                    ['S', {name: 'URI'}],
                    ['URI', {literal: asciiBytes('mailto:reader@example.org')}],
                ],
            }),
            createActionBookmark('Remote PDF', {
                dict: [
                    ['S', {name: 'GoToR'}],
                    ['F', {literal: asciiBytes('sibling.pdf')}],
                    ['D', [1, {name: 'Fit'}]],
                ],
            }),
            createActionBookmark('Launch App', {
                dict: [
                    ['S', {name: 'Launch'}],
                    ['F', {literal: asciiBytes('tool.exe')}],
                ],
            }),
            createActionBookmark('Script Link', {
                dict: [
                    ['S', {name: 'URI'}],
                    ['URI', {literal: asciiBytes('javascript:alert(1)')}],
                ],
            }),
            createActionBookmark('File Link', {
                dict: [
                    ['S', {name: 'URI'}],
                    ['URI', {literal: asciiBytes('file:///etc/passwd')}],
                ],
            }),
        ]);

        const byTitle = new Map(treeStub.items.map((item) => [item.title, item]));
        expect(byTitle.get('HTTPS Link')?.tooltip).toBe('https://example.org/reference');
        expect(byTitle.get('Mail Link')?.tooltip).toBe('mailto:reader@example.org');
        expect(byTitle.get('Remote PDF')?.tooltip).toBe('bookmarks.remoteDocumentTarget:sibling.pdf');
        expect(byTitle.get('Launch App')?.tooltip).toBe('bookmarks.launchTarget:tool.exe');
        expect(byTitle.get('Script Link')?.tooltip).toBeUndefined();
        expect(byTitle.get('File Link')?.tooltip).toBeUndefined();

        const httpsId = byTitle.get('HTTPS Link')!.id;
        // Activation without a real click or keyboard event stays inert.
        treeStub.activate(httpsId);
        expect(mocks.openExternal).not.toHaveBeenCalled();

        // Primary click opens normalized HTTPS URL once.
        treeStub.activate(httpsId, new MouseEvent('click', {button: 0}));
        expect(mocks.openExternal).toHaveBeenCalledTimes(1);
        expect(mocks.openExternal).toHaveBeenLastCalledWith('https://example.org/reference');

        // Enter key opens mailto URL.
        treeStub.activate(byTitle.get('Mail Link')!.id, new KeyboardEvent('keydown', {key: 'Enter'}));
        expect(mocks.openExternal).toHaveBeenCalledTimes(2);
        expect(mocks.openExternal).toHaveBeenLastCalledWith('mailto:reader@example.org');

        // GoToR, Launch, javascript:, and file: stay inert on click.
        for (const inertTitle of ['Remote PDF', 'Launch App', 'Script Link', 'File Link']) {
            treeStub.activate(byTitle.get(inertTitle)!.id, new MouseEvent('click', {button: 0}));
        }
        expect(mocks.openExternal).toHaveBeenCalledTimes(2);
        expect(goToPage).not.toHaveBeenCalled();
    });

    it('does not launch external URI bookmarks while editing bookmarks', async () => {
        await mountOutline(
            [
                createActionBookmark('HTTPS Link', {
                    dict: [
                        ['S', {name: 'URI'}],
                        ['URI', {literal: asciiBytes('https://example.org/reference')}],
                    ],
                }),
            ],
            {isEditMode: true},
        );

        treeStub.activate(treeStub.items[0]!.id, new MouseEvent('click', {button: 0}));
        expect(mocks.openExternal).not.toHaveBeenCalled();
    });
});
