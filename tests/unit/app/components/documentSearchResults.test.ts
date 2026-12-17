// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive } from 'vue';
import type { ISearchIndexCoverage } from '@contracts/search';
import type { IDocumentSearchMatch } from '@app/modules/document-viewer/search/documentSearch';
import DocumentSearchResults from '@app/components/document-viewer/DocumentSearchResults.vue';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string, values?: Record<string, unknown>) => `${key}:${JSON.stringify(values ?? {})}` }),
}));

const Stub = defineComponent({ setup: () => () => h('i') });

interface ISearchResultsHarnessState {
    results: IDocumentSearchMatch[];
    coverage?: ISearchIndexCoverage;
    isActive?: boolean;
    isSearching?: boolean;
    currentResultIndex: number;
    currentResultNavigationId: number;
}

function match(pageIndex: number, matchIndex: number): IDocumentSearchMatch {
    return {
        pageIndex,
        pageMatchIndex: 0,
        matchIndex,
        startOffset: 0,
        endOffset: 7,
        excerpt: {
            before: 'before ',
            match: 'lezgian',
            after: ' after',
            prefix: false,
            suffix: false,
        },
    };
}

const activeUnmounts = new Set<() => void>();

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
});

async function mountResults(state: ISearchResultsHarnessState) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(DocumentSearchResults, {
                    isActive: state.isActive,
                    results: state.results,
                    currentResultIndex: state.currentResultIndex,
                    currentResultNavigationId: state.currentResultNavigationId,
                    searchQuery: 'lezgian',
                    isSearching: state.isSearching,
                    searchProgress: state.coverage
                        ? {
                              processed: state.coverage.pagesScanned,
                              total: state.coverage.pageCount,
                              coverage: state.coverage,
                          }
                        : undefined,
                }),
        }),
    );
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
    app.component('UIcon', Stub);
    app.component('UProgress', Stub);
    app.mount(host);
    await nextTick();
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return {
        host,
    };
}

describe('DocumentSearchResults', () => {
    it('distinguishes incomplete zero matches and keeps a coverage notice beside matches', async () => {
        const coverage = {
            pageCount: 3,
            pagesScanned: 2,
            pagesWritten: 1,
            truncated: true,
            missingTextPageSample: [],
        };
        const state = reactive<ISearchResultsHarnessState>({
            results: [],
            coverage,
            currentResultIndex: -1,
            currentResultNavigationId: 0,
        });
        const { host } = await mountResults(state);
        await nextTick();
        expect(host.textContent).toContain('searchResults.noResultsInCoverage');
        expect(host.textContent).toContain('searchResults.incompleteCoverageHint');
        state.results = [match(0, 0)];
        await nextTick();
        expect(host.textContent).toContain('searchResults.incompleteCoverage');
        state.coverage = {
            ...coverage,
            pagesScanned: 3,
            pagesWritten: 3,
            truncated: false,
        };
        state.coverage.incompleteText = true;
        await nextTick();
        expect(host.textContent).toContain('searchResults.incompleteText');
        expect(host.textContent).not.toContain('searchResults.incompleteCoverageHint');
        state.results = [];
        await nextTick();
        expect(host.textContent).toContain('searchResults.noResultsInCoverage');
        expect(host.textContent).toContain('searchResults.incompleteText');
        delete state.coverage.incompleteText;
        await nextTick();
        expect(host.textContent).toContain('searchResults.noResults:');
        expect(host.textContent).not.toContain('searchResults.incompleteCoverage');
    });

    it('skips virtual row rendering while inactive and hydrates once activated', async () => {
        const state = reactive<ISearchResultsHarnessState>({
            isActive: false,
            results: [match(0, 0), match(1, 1)],
            isSearching: true,
            currentResultIndex: 0,
            currentResultNavigationId: 1,
        });
        const { host } = await mountResults(state);
        await nextTick();
        expect(host.querySelectorAll('.document-search-results-group-toggle')).toHaveLength(0);

        state.isActive = true;
        await nextTick();
        expect(host.querySelectorAll('.document-search-results-group-toggle')).toHaveLength(2);
    });
});
