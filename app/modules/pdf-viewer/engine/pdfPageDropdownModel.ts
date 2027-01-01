import type { TPdfViewMode } from '@contracts/shared';
import { stepBySpread } from '@app/utils/pdfViewMode';
import {
    getPageIndicatorLayoutMetrics,
    getVisiblePageLabel,
    isImplicitDefaultPageLabels,
    type TDocumentPageLabelLookup,
} from '@app/modules/document-viewer/public/pageLabels';

export interface IPdfPageDropdownDisplayPageOptions {
    currentPage: number;
    navigationPage?: number | undefined;
    totalPages: number;
}

export interface IPdfPageDropdownIndicatorOptions {
    page: number;
    pageLabels: TDocumentPageLabelLookup;
    totalPages: number;
}

function normalizePdfPageDropdownPage(page: number, totalPages: number) {
    if (!Number.isFinite(page)) {
        return 1;
    }
    if (totalPages <= 0) {
        return Math.max(Math.trunc(page), 1);
    }
    const maxPage = Number.isFinite(totalPages) ? Math.max(Math.trunc(totalPages), 1) : 1;

    return Math.min(Math.max(Math.trunc(page), 1), maxPage);
}

export function stepPdfPageDropdownCommand(page: number, viewMode: TPdfViewMode, totalPages: number, direction: -1 | 1) {
    return stepBySpread(Math.max(1, Math.trunc(page)), viewMode, totalPages > 0 ? totalPages : Number.MAX_SAFE_INTEGER, direction);
}

export function resolvePdfPageDropdownDisplayPage(options: IPdfPageDropdownDisplayPageOptions) {
    const page =
        typeof options.navigationPage === 'number' && Number.isFinite(options.navigationPage)
            ? options.navigationPage
            : options.currentPage;

    return normalizePdfPageDropdownPage(page, options.totalPages);
}

export function getPdfPageDropdownInputLabel(page: number, pageLabels: TDocumentPageLabelLookup) {
    const label = getVisiblePageLabel(page, pageLabels) ?? '';
    return label.trim() || page.toString();
}

export function getPdfPageDropdownIndicatorParts(options: IPdfPageDropdownIndicatorOptions) {
    // A field with nothing to count stays empty rather than showing a dash.
    if (options.totalPages <= 0) {
        return {
            primary: '',
            secondary: '',
        };
    }

    const page = normalizePdfPageDropdownPage(options.page, options.totalPages);
    const logical = getVisiblePageLabel(page, options.pageLabels) ?? '';
    if (!logical || logical === String(page)) {
        return {
            primary: String(page),
            secondary: '',
        };
    }

    return {
        primary: logical,
        secondary: `(${page})`,
    };
}

export function resolveEffectivePdfPageLabels(pageLabels: TDocumentPageLabelLookup, totalPages: number): TDocumentPageLabelLookup {
    if (!pageLabels) {
        return null;
    }
    if (Array.isArray(pageLabels)) {
        return pageLabels.length === totalPages ? pageLabels : null;
    }
    return 'totalPages' in pageLabels && pageLabels.totalPages === totalPages && !isImplicitDefaultPageLabels(pageLabels.ranges, totalPages)
        ? pageLabels
        : null;
}

export function getPdfPageDropdownDisplayState(options: IPdfPageDropdownIndicatorOptions) {
    const effectivePageLabels = resolveEffectivePdfPageLabels(options.pageLabels, options.totalPages);
    const parts = getPdfPageDropdownIndicatorParts({
        page: options.page,
        pageLabels: effectivePageLabels,
        totalPages: options.totalPages,
    });
    if (options.totalPages <= 0) {
        return {
            effectivePageLabels,
            parts,
            label: undefined,
            style: undefined,
        };
    }
    const metrics = getPageIndicatorLayoutMetrics(options.totalPages, effectivePageLabels, true);
    return {
        effectivePageLabels,
        parts,
        label: `${parts.secondary ? `${parts.primary} ${parts.secondary}` : parts.primary} / ${options.totalPages}`,
        style: {
            '--page-current-width-ch': `${metrics.currentWidthCh}ch`,
            '--page-total-width-ch': `${metrics.totalWidthCh}ch`,
        },
    };
}
