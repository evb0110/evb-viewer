import { requirePageNumber } from '@contracts/pageNumbers';
import { describe, expect, it } from 'vitest';
import { shouldShowPdfViewportPageSkeleton } from '@app/modules/pdf-viewer/runtime/navigation/shouldShowPdfViewportPageSkeleton';

describe('PDF viewport-session visual projection', () => {
    it('keeps the chassis as the sole skeleton owner during an exact opening frame', () => {
        expect(
            shouldShowPdfViewportPageSkeleton({
                fallbackVisible: true,
                isEmptyToDocumentTransition: true,
                isViewportTransitionActive: true,
                pageNumber: requirePageNumber(1),
                totalPages: 10,
                viewMode: 'single',
                visual: {
                    error: null,
                    generation: 1,
                    kind: 'page',
                    pageNumber: 1,
                    presentation: 'skeleton',
                },
            }),
        ).toBe(false);
    });

    it('shows the page-track skeleton for post-open navigation', () => {
        expect(
            shouldShowPdfViewportPageSkeleton({
                fallbackVisible: false,
                isEmptyToDocumentTransition: false,
                isViewportTransitionActive: true,
                pageNumber: requirePageNumber(2),
                totalPages: 10,
                viewMode: 'single',
                visual: {
                    error: null,
                    generation: 1,
                    kind: 'page',
                    pageNumber: 2,
                    presentation: 'skeleton',
                },
            }),
        ).toBe(true);
    });

    it('uses current page demand when the retained visual belongs to a longer document', () => {
        expect(
            shouldShowPdfViewportPageSkeleton({
                fallbackVisible: true,
                isEmptyToDocumentTransition: false,
                isViewportTransitionActive: true,
                pageNumber: requirePageNumber(3),
                totalPages: 3,
                viewMode: 'single',
                visual: {
                    error: null,
                    generation: 1,
                    kind: 'page',
                    pageNumber: 383,
                    presentation: 'skeleton',
                },
            }),
        ).toBe(true);
    });
});
