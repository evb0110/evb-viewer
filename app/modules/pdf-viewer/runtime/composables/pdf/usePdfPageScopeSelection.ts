import {
    createAllPageSelection,
    createExplicitPageSelection,
    createPredicatePageSelection,
    normalizeSelectedPageNumbers,
    pageSelectionCount,
} from '@app/utils/pdfPageSelection';
import type { TPageSelection } from '@app/utils/pdfPageSelection';
import { getVisiblePageLabel, type TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';

export type TPdfPageScope = 'all' | 'current' | 'selected' | 'range' | 'even' | 'odd';

interface IPdfPageScopeSelectionOptions {
    totalPages: () => number;
    currentPage: () => number;
    pageLabels?: () => TDocumentPageLabelLookup | null | undefined;
    formatPdfPage?: (page: number) => string;
    selectedPages?: () => number[];
    selectedPageSelection?: () => TPageSelection | null;
    resolveRangeSelection?: () => TPageSelection | null;
}

export const usePdfPageScopeSelection = (options: IPdfPageScopeSelectionOptions) => {
    const chosenScope = ref<TPdfPageScope>('all');
    const rangeInput = ref('');
    const rangeTouched = ref(false);
    /** Choosing another scope starts its range validation afresh. */
    const scope = computed<TPdfPageScope>({
        get: () => chosenScope.value,
        set: (next) => {
            if (next !== chosenScope.value) {
                chosenScope.value = next;
                rangeTouched.value = false;
            }
        },
    });

    const normalizedSelectedPageSelection = computed<TPageSelection>(() => {
        const pageCount = options.totalPages();
        const provided = options.selectedPageSelection?.();
        if (provided && provided.pageCount === pageCount) {
            return provided;
        }
        return createExplicitPageSelection(pageCount, normalizeSelectedPageNumbers(options.selectedPages?.() ?? [], pageCount));
    });

    const currentPageCaption = computed(() => {
        const page = options.currentPage();
        const label = getVisiblePageLabel(page, options.pageLabels?.() ?? null);
        return label && label !== String(page) && options.formatPdfPage ? [label, options.formatPdfPage(page)].join(' · ') : page;
    });

    function resetScopeForOpen(defaultScope?: TPdfPageScope) {
        scope.value = defaultScope ?? (pageSelectionCount(normalizedSelectedPageSelection.value) > 0 ? 'selected' : 'all');
        rangeInput.value = '';
        rangeTouched.value = false;
    }

    function resolveScopedPageSelection(): TPageSelection | null | undefined {
        const pageCount = options.totalPages();
        switch (scope.value) {
            case 'all':
                return createAllPageSelection(pageCount);
            case 'current': {
                const page = options.currentPage();
                return page >= 1 && page <= pageCount ? createExplicitPageSelection(pageCount, [page]) : null;
            }
            case 'even':
                return createPredicatePageSelection(pageCount, 'even');
            case 'odd':
                return createPredicatePageSelection(pageCount, 'odd');
            case 'selected':
                return pageSelectionCount(normalizedSelectedPageSelection.value) > 0 ? normalizedSelectedPageSelection.value : null;
            case 'range':
                return options.resolveRangeSelection?.() ?? null;
        }
    }

    watch(normalizedSelectedPageSelection, (selection) => {
        if (scope.value === 'selected' && pageSelectionCount(selection) === 0) {
            scope.value = 'all';
        }
    });

    return {
        scope,
        rangeInput,
        rangeTouched,
        currentPageCaption,
        normalizedSelectedPageSelection,
        resetScopeForOpen,
        resolveScopedPageSelection,
    };
};
