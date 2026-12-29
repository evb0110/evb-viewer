import { uniq } from 'es-toolkit/array';
import type { TPageSelection } from '@pdf-core/pdfPageSelection';
import {
    createExplicitPageSelection as createCompactExplicitPageSelection,
    isPageSelected as isPageInSelection,
} from '@pdf-core/pdfPageSelection';
export type {
    IAllPageSelection,
    IComplementPageSelection,
    IEmptyPageSelection,
    IExceptionPageSelection,
    IExplicitPageSelection,
    IPredicatePageSelection,
    IRangePageSelection,
    IPageMoveRange,
    IPageMoveRangeSegment,
    IPageMoveRanges,
    IMappedPageSelection,
    TPageSelection,
    TPageMoveOperation,
    TPageSelectionPredicate,
} from '@pdf-core/pdfPageSelection';
export {
    buildPageMoveOrder,
    createAllPageSelection,
    createComplementOfPageSelection,
    createComplementPageSelection,
    createEmptyPageSelection,
    createExplicitPageSelection,
    createMappedPageSelection,
    createPageMoveRange,
    createPageMoveRanges,
    createPredicatePageSelection,
    createRangePageSelection,
    invertPageSelection,
    isPageSelected,
    isPageMoveNoOp,
    isPageMoveOperationNoOp,
    isPageMoveRangesNoOp,
    iteratePageSelection,
    iteratePageSelectionBatches,
    iteratePageSelectionRanges,
    mapPageNumberAfterPageMove,
    mapPageNumberBeforePageMove,
    materializePageSelection,
    pageMoveRangeLength,
    pageMoveRangesRestInsertIndex,
    pageMoveRangesSelectedPageCount,
    pageMoveRestInsertIndex,
    pageSelectionCount,
    togglePageSelection,
} from '@pdf-core/pdfPageSelection';

export interface IPageThumbnailClickModifiers {
    shiftKey?: boolean;
    metaKey?: boolean;
    ctrlKey?: boolean;
}

export function shouldSelectPageFromThumbnailClick(modifiers: IPageThumbnailClickModifiers) {
    return modifiers.shiftKey === true || modifiers.metaKey === true || modifiers.ctrlKey === true;
}

export function resolveThumbnailContextMenuSelection(page: number, selection: TPageSelection, totalPages: number): TPageSelection {
    if (selection.pageCount === totalPages && isPageInSelection(selection, page)) {
        return selection;
    }
    return createCompactExplicitPageSelection(totalPages, [page]);
}

export function normalizeSelectedPageNumbers(selectedPages: number[], totalPages: number): number[] {
    return uniq(selectedPages)
        .filter((page) => Number.isInteger(page) && page >= 1 && page <= totalPages)
        .sort((left, right) => left - right);
}
