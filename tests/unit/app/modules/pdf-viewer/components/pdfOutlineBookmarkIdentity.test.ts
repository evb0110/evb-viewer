import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';
import type { IPdfDocument } from '@app/types/pdfDocument';

// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PropType } from 'vue';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import type { IPdfBookmarkChangePayload } from '@app/types/pdfUi';
import type { IDocumentBookmarkTreeItem } from '@app/modules/document-viewer/bookmarks/documentBookmarks';
import PdfOutline from '@app/modules/pdf-viewer/components/PdfOutline.vue';
import { requirePageIndex } from '@contracts/pageNumbers';
import { requireDocumentRef } from '@contracts/documentRef';
import { cast } from '@tests/helpers/cast';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

interface ITreeStubState {
    items: readonly IDocumentBookmarkTreeItem[];
    activeId: string | null;
    activate: (id: string) => void;
    expandedIds: ReadonlySet<string>;
    toggleExpand: (id: string) => void;
}

const treeStub: ITreeStubState = {
    items: [],
    activeId: null,
    activate: () => undefined,
    expandedIds: new Set<string>(),
    toggleExpand: () => undefined,
};

const outlineItemRenames = new Map<string, (title: string) => void>();

vi.mock('@app/components/document-viewer/DocumentBookmarkTree.vue', async () => {
    const vue = await import('vue');
    return {
        default: vue.defineComponent({
            props: {
                items: {
                    type: Array as PropType<IDocumentBookmarkTreeItem[]>,
                    required: true,
                },
                activeId: {
                    type: String,
                    default: null,
                },
                displayMode: {
                    type: String,
                    required: true,
                },
                expandedIds: {
                    type: Object as PropType<Set<string>>,
                    required: true,
                },
                activePathIds: {
                    type: Object as PropType<Set<string>>,
                    required: true,
                },
            },
            emits: ['activate', 'toggle-expand', 'save-edit'],
            setup: (props, { emit }) => {
                vue.watchEffect(() => {
                    treeStub.items = props.items;
                    outlineItemRenames.clear();
                    for (const item of props.items) {
                        outlineItemRenames.set(item.id, (title: string) =>
                            emit('save-edit', {
                                id: item.id,
                                title,
                            }),
                        );
                    }
                    treeStub.activeId = props.activeId;
                    treeStub.expandedIds = props.expandedIds;
                });
                treeStub.toggleExpand = (id: string) => emit('toggle-expand', id);
                treeStub.activate = (id: string) => emit('activate', id);
                return () => vue.h('div', { 'data-tree-stub': '' });
            },
        }),
    };
});

function stubComponent(marker: string) {
    const component = defineComponent({
        inheritAttrs: false,
        setup: () => () => h('div', { [marker]: '' }),
    });
    return { default: component };
}

const documentOutline: IPdfBookmarkEntry[] = [];
let readOutlineHandler: () => Promise<IPdfBookmarkEntry[]> = async () => documentOutline;
let addRootBookmark: () => void = () => undefined;

vi.mock('@app/utils/platformDocuments', () => ({ getPageOpsCapability: () => ({ readOutline: () => readOutlineHandler() }) }));
vi.mock('@app/components/document-viewer/DocumentBookmarkToolbar.vue', async () => {
    const vue = await import('vue');
    return {
        default: vue.defineComponent({
            inheritAttrs: false,
            emits: ['add-root-bookmark'],
            setup: (_, { emit }) => {
                addRootBookmark = () => emit('add-root-bookmark');
                return () => vue.h('div', { 'data-toolbar-stub': '' });
            },
        }),
    };
});
vi.mock('@app/components/document-viewer/DocumentPanelEmptyState.vue', () => stubComponent('data-empty-stub'));
vi.mock('@app/components/AppSpinner.vue', () => stubComponent('data-spinner-stub'));
vi.mock('@app/modules/pdf-viewer/components/PdfOutlineContextMenu.vue', () => stubComponent('data-context-menu-stub'));

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    readOutlineHandler = async () => documentOutline;
    addRootBookmark = () => undefined;
    outlineItemRenames.clear();
    treeStub.items = [];
    treeStub.expandedIds = new Set<string>();
});

function createEntry(title: string, overrides: Partial<IPdfBookmarkEntry> = {}): IPdfBookmarkEntry {
    return {
        title,
        pageIndex: requirePageIndex(1),
        pageYRatio: null,
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items: [],
        ...overrides,
    };
}

async function mountOutline(options: {
    /** The document's bookmarks; undefined until it has read them. */
    bookmarkItems: IPdfBookmarkEntry[] | undefined;
    isEditMode?: boolean;
    pdfDocument?: IPdfDocument | null;
    syncChanges?: boolean;
}) {
    const state = reactive({
        currentPage: 1,
        pdfDocument: options.pdfDocument ?? null,
        documentRef: options.pdfDocument ? requireDocumentRef('/working/outline.pdf') : null,
        bookmarkItems: options.bookmarkItems,
        bookmarksDirty: false,
        isEditMode: options.isEditMode ?? false,
    });
    const changes: IPdfBookmarkChangePayload[] = [];
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(PdfOutline, {
                    pdfDocument: state.pdfDocument,
                    documentRef: state.documentRef,
                    currentPage: state.currentPage,
                    isEditMode: state.isEditMode,
                    bookmarkItems: state.bookmarkItems,
                    bookmarksDirty: state.bookmarksDirty,
                    onBookmarksChange: (payload: IPdfBookmarkChangePayload) => {
                        changes.push(payload);
                        if (options.syncChanges) {
                            state.bookmarkItems = payload.bookmarks;
                            state.bookmarksDirty = payload.dirty;
                        }
                    },
                    'onUpdate:isEditMode': (value: boolean) => {
                        state.isEditMode = value;
                    },
                }),
        }),
    );
    app.component('AppButton', stubComponent('data-button-stub').default);
    app.mount(host);
    await nextTick();
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);

    async function applyExternalBookmarks(entries: IPdfBookmarkEntry[]) {
        state.bookmarkItems = entries;
        state.bookmarksDirty = true;
        await nextTick();
        await nextTick();
    }

    return {
        applyExternalBookmarks,
        changes,
        host,
        state,
        unmount,
    };
}

function createBaseOutline() {
    return [
        createEntry('Alpha', { pageIndex: requirePageIndex(1) }),
        createEntry('Beta', {
            pageIndex: requirePageIndex(2),
            items: [createEntry('Beta child', { pageIndex: requirePageIndex(3) })],
        }),
    ];
}

describe('PdfOutline bookmark identity and dirty comparison', () => {
    it('reports dirty only while the outline differs from its baseline', async () => {
        const outline = await mountOutline({
            bookmarkItems: createBaseOutline(),
            isEditMode: true,
        });
        const firstId = [...outlineItemRenames.keys()][0] ?? '';

        outlineItemRenames.get(firstId)?.('Renamed');
        await nextTick();
        expect(outline.changes.at(-1)?.dirty).toBe(true);

        outlineItemRenames.get(firstId)?.('  Alpha  ');
        await nextTick();
        expect(outline.changes.at(-1)?.dirty).toBe(false);
    });
    it('never persists bookmark ids, so no positional identity can leak into saved state', async () => {
        const outline = await mountOutline({
            bookmarkItems: createBaseOutline(),
            isEditMode: true,
        });
        const firstId = [...outlineItemRenames.keys()][0] ?? '';
        outlineItemRenames.get(firstId)?.('Renamed');
        await nextTick();

        const persisted = outline.changes.at(-1)?.bookmarks ?? [];
        function assertIdFree(entries: readonly IPdfBookmarkEntry[]) {
            for (const entry of entries) {
                expect(Object.keys(entry)).not.toContain('id');
                assertIdFree(entry.items);
            }
        }

        expect(persisted).not.toHaveLength(0);
        assertIdFree(persisted);

        // A late outline reply from an earlier document must not reset the draft id counter of the active document.
        const flushTurn = async () => {
            await new Promise((resolve) => setTimeout(resolve, 0));
            await nextTick();
        };
        for (const late of [false, true]) {
            const waiters: Array<(entries: IPdfBookmarkEntry[]) => void> = [];
            readOutlineHandler = () => new Promise<IPdfBookmarkEntry[]>((resolve) => waiters.push(resolve));
            const docA = cast<IPdfDocument>({ destroyed: false, numPages: 5 });
            const docB = cast<IPdfDocument>({ destroyed: false, numPages: 5 });
            const race = await mountOutline({
                pdfDocument: docA,
                bookmarkItems: undefined,
                isEditMode: true,
                syncChanges: true,
            });
            const resolveA = waiters.shift()!;
            race.state.pdfDocument = docB;
            race.state.documentRef = requireDocumentRef('/working/outline-b.pdf');
            await nextTick();
            const resolveB = waiters.shift()!;

            if (!late) {
                resolveA([createEntry('original A')]);
                await flushTurn();
            }
            resolveB([createEntry('original B')]);
            await flushTurn();

            addRootBookmark();
            await flushTurn();
            const firstDraftId = treeStub.items.at(-1)!.id;
            outlineItemRenames.get(firstDraftId)?.('first edit');
            await flushTurn();
            expect(race.changes.at(-1)?.bookmarks.map((entry) => entry.title)).toEqual(['original B', 'first edit']);

            if (late) {
                resolveA([createEntry('original A')]);
                await flushTurn();
            }
            addRootBookmark();
            await flushTurn();
            const secondDraftId = treeStub.items.at(-1)!.id;
            expect(secondDraftId).not.toBe(firstDraftId);
            outlineItemRenames.get(secondDraftId)?.('second edit');
            await flushTurn();
            expect(race.changes.at(-1)?.bookmarks.map((entry) => entry.title)).toEqual(['original B', 'first edit', 'second edit']);
            race.unmount();
        }
    });
});
