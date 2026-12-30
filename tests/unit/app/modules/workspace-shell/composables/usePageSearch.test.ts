import { computed, effectScope, nextTick, ref } from 'vue';
import { describe, expect, it, vi } from 'vitest';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TDocumentSidebarTab } from '@app/modules/document-viewer/sidebar/documentSidebarTabs';
import { useDocumentSidebarCapabilitySession } from '@app/modules/document-viewer/sidebar/useDocumentSidebarCapabilitySession';
import { usePageSearch } from '@app/modules/workspace-shell/composables/usePageSearch';

interface ICreatePageSearchOptions {
    tabs?: readonly TDocumentSidebarTab[];
    showSidebar?: boolean;
    sidebarTab?: TDocumentSidebarTab;
    workingCopyPath?: TDocumentRef | null;
    documentRevisionToken?: TDocumentRevisionToken | null;
    totalPages?: number;
}

const PDF_A = parseDocumentRef('/tmp/doc-a.pdf')!;
const REV_1 = requireDocumentRevisionToken('rev-1');

function createPageSearch(options: ICreatePageSearchOptions = {}) {
    const state = {
        showSidebar: ref(options.showSidebar ?? false),
        sidebarTab: ref<TDocumentSidebarTab>(options.sidebarTab ?? 'thumbnails'),
        dragMode: ref(false),
        workingCopyPath: ref<TDocumentRef | null>(options.workingCopyPath ?? null),
        documentRevisionToken: ref<TDocumentRevisionToken | null>(options.documentRevisionToken ?? null),
        totalPages: ref(options.totalPages ?? 0),
        searchQuery: ref(''),
        searchOptions: ref({
            matchCase: false,
            wholeWord: false,
            useRegex: false,
        }),
    };
    const ready = ref(options.tabs !== undefined);
    const offeredTabs = ref<readonly TDocumentSidebarTab[]>(options.tabs ?? []);
    const sidebarTabs = useDocumentSidebarCapabilitySession({
        preferredTab: state.sidebarTab,
        capabilitiesReady: computed(() => ready.value),
        capabilities: computed(() => ({
            annotations: offeredTabs.value.includes('annotations'),
            bookmarks: offeredTabs.value.includes('bookmarks'),
            pages: offeredTabs.value.includes('thumbnails'),
            search: offeredTabs.value.includes('search'),
        })),
    });
    const clearSearch = vi.fn();
    const search = vi.fn(async () => true);
    const scope = effectScope();
    const pageSearch = scope.run(() =>
        usePageSearch({
            ...state,
            sidebarTabs,
            search,
            goToResult: vi.fn(),
            setResultIndex: vi.fn(),
            clearSearch,
        }),
    );
    if (!pageSearch) {
        throw new Error('usePageSearch test harness failed to initialize');
    }
    return {
        ...state,
        clearSearch,
        search,
        pageSearch,
        stop: () => scope.stop(),
    };
}

describe('usePageSearch sidebar tab selection', () => {
    it('refuses to open a search tab the active format does not have', async () => {
        const harness = createPageSearch({
            tabs: ['thumbnails'],
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 10,
        });

        harness.pageSearch.openSearch();
        await nextTick();

        expect(harness.showSidebar.value).toBe(false);
        expect(harness.sidebarTab.value).toBe('thumbnails');
        expect(harness.pageSearch.searchFocusRequest.value).toBe(0);
        harness.stop();
    });

    it('opens and focuses the search tab when the format supports search', () => {
        const harness = createPageSearch({ tabs: ['thumbnails', 'search'] });

        harness.pageSearch.openSearch();

        expect(harness.showSidebar.value).toBe(true);
        expect(harness.sidebarTab.value).toBe('search');
        expect(harness.pageSearch.searchFocusRequest.value).toBe(1);
        harness.stop();
    });
});
