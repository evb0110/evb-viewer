import { computed, effectScope, nextTick, ref } from 'vue';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TDocumentSidebarTab } from '@app/modules/document-viewer/sidebar/documentSidebarTabs';
import { useDocumentSidebarCapabilitySession } from '@app/modules/document-viewer/sidebar/useDocumentSidebarCapabilitySession';
import { usePageSearch } from '@app/modules/workspace-shell/composables/usePageSearch';
import * as performanceProfileModule from '@app/utils/performanceProfile';

const mocks = vi.hoisted(() => ({
    isDesktop: true,
    warmIndex: vi.fn<(path: TDocumentRef, options?: { pageCount?: number; documentRevision?: TDocumentRevisionToken }) => Promise<boolean>>(
        async () => true,
    ),
    getSearchCapability: vi.fn(),
    debugLog: vi.fn(),
}));

vi.mock('@app/utils/platform', () => ({
    isDesktopPlatformActive: () => mocks.isDesktop,
}));

vi.mock('@app/utils/getSearchCapability', () => ({
    getSearchCapability: () => {
        mocks.getSearchCapability();
        return {
            warmIndex: mocks.warmIndex,
        };
    },
}));

vi.mock('@app/utils/browserLogger', () => ({
    BrowserLogger: {
        debug: mocks.debugLog,
    },
}));

interface ICreatePageSearchOptions {
    tabs?: readonly TDocumentSidebarTab[];
    isPdfDocument?: boolean;
    showSidebar?: boolean;
    sidebarTab?: TDocumentSidebarTab;
    workingCopyPath?: TDocumentRef | null;
    documentRevisionToken?: TDocumentRevisionToken | null;
    documentRevisionInfo?: { documentRef: TDocumentRef; token: TDocumentRevisionToken } | null;
    totalPages?: number;
}

const PDF_A = parseDocumentRef('/tmp/doc-a.pdf')!;
const PDF_B = parseDocumentRef('/tmp/doc-b.pdf')!;
const REV_1 = requireDocumentRevisionToken('rev-1');
const REV_2 = requireDocumentRevisionToken('rev-2');

function createPageSearch(options: ICreatePageSearchOptions = {}) {
    const initialPath = options.workingCopyPath ?? null;
    const initialToken = options.documentRevisionToken ?? null;
    const initialRevisionInfo =
        options.documentRevisionInfo !== undefined
            ? options.documentRevisionInfo
            : initialPath !== null && initialToken !== null
              ? { documentRef: initialPath, token: initialToken }
              : null;
    const state = {
        isPdfDocument: ref(options.isPdfDocument ?? true),
        showSidebar: ref(options.showSidebar ?? false),
        sidebarTab: ref<TDocumentSidebarTab>(options.sidebarTab ?? 'thumbnails'),
        dragMode: ref(false),
        workingCopyPath: ref<TDocumentRef | null>(initialPath),
        documentRevisionToken: ref<TDocumentRevisionToken | null>(initialToken),
        documentRevisionInfo: ref<{ documentRef: TDocumentRef; token: TDocumentRevisionToken } | null>(initialRevisionInfo),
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

beforeEach(() => {
    mocks.isDesktop = true;
    mocks.warmIndex.mockReset();
    mocks.warmIndex.mockResolvedValue(true);
    mocks.getSearchCapability.mockReset();
    mocks.debugLog.mockReset();
});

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
        expect(mocks.warmIndex).not.toHaveBeenCalled();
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

describe('usePageSearch desktop PDF search-index warmup', () => {
    it('warms once via openSearch with pageCount and documentRevision', async () => {
        const harness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 42,
        });

        harness.pageSearch.openSearch();
        await nextTick();

        expect(mocks.warmIndex).toHaveBeenCalledTimes(1);
        expect(mocks.warmIndex).toHaveBeenCalledWith(PDF_A, {
            pageCount: 42,
            documentRevision: REV_1,
        });
        harness.stop();
    });

    it('omits pageCount when zero and waits when documentRevisionInfo is missing', async () => {
        const harness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            workingCopyPath: PDF_A,
            documentRevisionToken: null,
            documentRevisionInfo: null,
            totalPages: 0,
        });

        harness.pageSearch.openSearch();
        await nextTick();
        expect(mocks.warmIndex).not.toHaveBeenCalled();

        harness.documentRevisionInfo.value = { documentRef: PDF_A, token: REV_1 };
        await nextTick();

        expect(mocks.warmIndex).toHaveBeenCalledTimes(1);
        expect(mocks.warmIndex).toHaveBeenCalledWith(PDF_A, { documentRevision: REV_1 });
        harness.stop();
    });

    it('waits until documentRevisionInfo.documentRef matches workingCopyPath across both replacement publication orders', async () => {
        const harness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            showSidebar: true,
            sidebarTab: 'search',
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 20,
        });
        await nextTick();
        expect(mocks.warmIndex).toHaveBeenCalledTimes(1);
        expect(mocks.warmIndex).toHaveBeenLastCalledWith(PDF_A, { pageCount: 20, documentRevision: REV_1 });

        // Order 1 (document open flow): B's revision publishes before workingCopyPath switches from A to B.
        harness.documentRevisionInfo.value = { documentRef: PDF_B, token: REV_2 };
        harness.documentRevisionToken.value = REV_2;
        await nextTick();
        expect(mocks.warmIndex).toHaveBeenCalledTimes(1);

        harness.workingCopyPath.value = PDF_B;
        harness.totalPages.value = 30;
        await nextTick();
        expect(mocks.warmIndex).toHaveBeenCalledTimes(2);
        expect(mocks.warmIndex).toHaveBeenLastCalledWith(PDF_B, { pageCount: 30, documentRevision: REV_2 });

        // Order 2 (optimized save flow): workingCopyPath switches back to A before A's new revision arrives.
        harness.workingCopyPath.value = PDF_A;
        harness.totalPages.value = 15;
        await nextTick();
        expect(mocks.warmIndex).toHaveBeenCalledTimes(2);

        harness.documentRevisionInfo.value = { documentRef: PDF_A, token: REV_1 };
        harness.documentRevisionToken.value = REV_1;
        await nextTick();
        expect(mocks.warmIndex).toHaveBeenCalledTimes(3);
        expect(mocks.warmIndex).toHaveBeenLastCalledWith(PDF_A, { pageCount: 15, documentRevision: REV_1 });
        harness.stop();
    });

    it('warms when switching the open sidebar to the search tab', async () => {
        const harness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            showSidebar: true,
            sidebarTab: 'thumbnails',
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 18,
        });

        expect(mocks.warmIndex).not.toHaveBeenCalled();

        harness.sidebarTab.value = 'search';
        await nextTick();

        expect(mocks.warmIndex).toHaveBeenCalledTimes(1);
        expect(mocks.warmIndex).toHaveBeenCalledWith(PDF_A, {
            pageCount: 18,
            documentRevision: REV_1,
        });
        harness.stop();
    });

    it('warms when opening the sidebar while search is already the active tab', async () => {
        const harness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            showSidebar: false,
            sidebarTab: 'search',
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 7,
        });

        expect(mocks.warmIndex).not.toHaveBeenCalled();

        harness.showSidebar.value = true;
        await nextTick();

        expect(mocks.warmIndex).toHaveBeenCalledTimes(1);
        expect(mocks.warmIndex).toHaveBeenCalledWith(PDF_A, {
            pageCount: 7,
            documentRevision: REV_1,
        });
        harness.stop();
    });

    it('does not warm in browser mode', async () => {
        mocks.isDesktop = false;
        const harness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 12,
        });

        harness.pageSearch.openSearch();
        await nextTick();

        expect(mocks.getSearchCapability).not.toHaveBeenCalled();
        expect(mocks.warmIndex).not.toHaveBeenCalled();
        harness.stop();
    });

    it('does not warm for non-PDF formats or when the search tab is unavailable', async () => {
        const nonPdf = createPageSearch({
            tabs: ['thumbnails', 'search'],
            isPdfDocument: false,
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 12,
        });

        nonPdf.pageSearch.openSearch();
        await nextTick();
        expect(mocks.warmIndex).not.toHaveBeenCalled();
        nonPdf.stop();

        const noSearchTab = createPageSearch({
            tabs: ['thumbnails'],
            isPdfDocument: true,
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 12,
        });

        noSearchTab.showSidebar.value = true;
        noSearchTab.sidebarTab.value = 'search';
        await nextTick();
        expect(mocks.warmIndex).not.toHaveBeenCalled();
        noSearchTab.stop();
    });

    it('deduplicates repeated open/close cycles and resets when revision or document changes', async () => {
        const harness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 25,
        });

        harness.pageSearch.openSearch();
        await nextTick();
        expect(mocks.warmIndex).toHaveBeenCalledTimes(1);

        harness.pageSearch.closeSearch();
        await nextTick();
        harness.pageSearch.openSearch();
        await nextTick();

        harness.showSidebar.value = false;
        await nextTick();
        harness.showSidebar.value = true;
        await nextTick();

        expect(mocks.warmIndex).toHaveBeenCalledTimes(1);

        // Changing revision while search is open warms the new revision once.
        harness.documentRevisionToken.value = REV_2;
        harness.documentRevisionInfo.value = { documentRef: PDF_A, token: REV_2 };
        await nextTick();
        expect(mocks.warmIndex).toHaveBeenCalledTimes(2);
        expect(mocks.warmIndex).toHaveBeenLastCalledWith(PDF_A, {
            pageCount: 25,
            documentRevision: REV_2,
        });

        // Changing document while closed resets deduplication for the next open.
        harness.pageSearch.closeSearch();
        await nextTick();
        harness.workingCopyPath.value = PDF_B;
        harness.documentRevisionToken.value = REV_1;
        harness.documentRevisionInfo.value = { documentRef: PDF_B, token: REV_1 };
        harness.totalPages.value = 9;
        await nextTick();
        expect(mocks.warmIndex).toHaveBeenCalledTimes(2);

        harness.pageSearch.openSearch();
        await nextTick();
        expect(mocks.warmIndex).toHaveBeenCalledTimes(3);
        expect(mocks.warmIndex).toHaveBeenLastCalledWith(PDF_B, {
            pageCount: 9,
            documentRevision: REV_1,
        });
        harness.stop();
    });

    it('swallows warmup rejections and logs them at debug level', async () => {
        const error = new Error('warmup canceled');
        mocks.warmIndex.mockRejectedValueOnce(error);

        const harness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 5,
        });

        expect(() => harness.pageSearch.openSearch()).not.toThrow();
        await nextTick();
        await Promise.resolve();

        expect(mocks.warmIndex).toHaveBeenCalledTimes(1);
        expect(mocks.debugLog).toHaveBeenCalledWith('pdf-search', 'Failed to prewarm search index', {
            path: PDF_A,
            pageCount: 5,
            documentRevision: REV_1,
            error,
        });
        harness.stop();
    });

    it('skips speculative search-index warmup on low-tier hosts while keeping eager warmup on high-tier hosts', async () => {
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });
        const highProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'high',
            hardwareConcurrency: 12,
            totalMemoryBytes: 32 * 1024 ** 3,
        });

        const lowSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(lowProfile);
        const lowHarness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 500,
        });
        try {
            lowHarness.pageSearch.openSearch();
            await nextTick();
            expect(mocks.warmIndex).not.toHaveBeenCalled();

            lowHarness.searchQuery.value = 'needle';
            await lowHarness.pageSearch.handleSearch();
            expect(lowHarness.search).toHaveBeenCalledOnce();
            expect(mocks.warmIndex).not.toHaveBeenCalled();
        } finally {
            lowHarness.stop();
            lowSpy.mockRestore();
        }

        const highSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(highProfile);
        const highHarness = createPageSearch({
            tabs: ['thumbnails', 'search'],
            workingCopyPath: PDF_A,
            documentRevisionToken: REV_1,
            totalPages: 500,
        });
        try {
            highHarness.pageSearch.openSearch();
            await nextTick();
            expect(mocks.warmIndex).toHaveBeenCalledTimes(1);
            expect(mocks.warmIndex).toHaveBeenCalledWith(PDF_A, {
                pageCount: 500,
                documentRevision: REV_1,
            });
        } finally {
            highHarness.stop();
            highSpy.mockRestore();
        }
    });
});
