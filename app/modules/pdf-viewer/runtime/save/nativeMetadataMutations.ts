import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { IPdfNativeOpeningPageMutation } from '@contracts/electronApiDocuments';
import { requirePageIndex } from '@contracts/pageNumbers';
import { normalizePageLabelRanges } from '@app/modules/document-viewer/public/pageLabels';

export function buildNativePageLabelsMutationForSave(opts: {
    pageLabelsDirty: boolean;
    totalPageCount: number;
    pageLabelRanges: IPdfPageLabelRange[] | null;
}) {
    if (!opts.pageLabelsDirty) {
        return null;
    }
    if (!opts.pageLabelRanges || opts.totalPageCount <= 0) {
        return null;
    }
    return {
        totalPages: opts.totalPageCount,
        ranges: normalizePageLabelRanges(opts.pageLabelRanges, opts.totalPageCount),
    };
}

export function buildNativeBookmarksMutationForSave(opts: {
    bookmarksDirty: boolean;
    totalPageCount: number;
    bookmarkItems: IPdfBookmarkEntry[] | null;
    untitledBookmarkLabel: string;
}) {
    if (!opts.bookmarksDirty) {
        return null;
    }
    if (!opts.bookmarkItems || opts.totalPageCount <= 0) {
        return null;
    }
    return {
        totalPages: opts.totalPageCount,
        untitledLabel: opts.untitledBookmarkLabel,
        items: opts.bookmarkItems,
    };
}

export function buildNativeOpeningPageMutationForSave(opts: {
    openingPageDirty: boolean;
    totalPageCount: number;
    openingPage: number | null;
}): IPdfNativeOpeningPageMutation | null {
    if (!opts.openingPageDirty) {
        return null;
    }
    if (opts.totalPageCount <= 0) {
        return null;
    }
    if (opts.openingPage === null || opts.openingPage <= 1) {
        return {
            totalPages: opts.totalPageCount,
            pageIndex: null,
        };
    }
    if (!Number.isSafeInteger(opts.openingPage) || opts.openingPage > opts.totalPageCount) {
        return null;
    }
    return {
        totalPages: opts.totalPageCount,
        pageIndex: requirePageIndex(opts.openingPage - 1),
    };
}
