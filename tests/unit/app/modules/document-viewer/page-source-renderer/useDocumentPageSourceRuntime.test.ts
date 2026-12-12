import {
    buildDocumentPageSourceScrollLayout,
    createLayoutPhysicalScrollSession,
    getLayoutContentHeight,
    getLayoutPhysicalScrollSegment,
    PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT,
} from '@app/modules/document-viewer/layout/pdfPageLayoutMetrics';
import { describe, expect, it, vi } from 'vitest';
import {
    resolveDocumentPageDisplayLayoutsBounded,
    resolveDocumentPageHeightsBounded,
    resolveDocumentPageSourceReadyEdgeSemanticPage,
    resolveDocumentPageSourceRenderConcurrency,
} from '@app/modules/document-viewer/page-source-renderer/useDocumentPageSourceRuntime';
import {
    createProvisionalDocumentPageMetrics,
    isSparseDocumentPageMetrics,
} from '@app/modules/document-viewer/page-source-renderer/loadPrioritizedDocumentPageMetrics';

describe('document page-source ready-edge reconciliation', () => {
    it('preserves the committed navigation target until a trusted page is observed', () => {
        expect(
            resolveDocumentPageSourceReadyEdgeSemanticPage({
                lifecycle: 'ready',
                requestedPage: 11,
                committedPage: 11,
                observedPage: null,
            }),
        ).toBe(11);
    });

    it('does not reconcile before the viewport session is ready', () => {
        expect(
            resolveDocumentPageSourceReadyEdgeSemanticPage({
                lifecycle: 'opening',
                requestedPage: 11,
                committedPage: 11,
                observedPage: null,
            }),
        ).toBeNull();
    });
});

describe('document page-source layout memory bounds', () => {
    it('fits a sparse continuous document to its widest page without reading every page', () => {
        const metrics = createProvisionalDocumentPageMetrics(1_000_000, {
            widthPoints: 600,
            heightPoints: 800,
            rotation: 0,
        });
        if (!isSparseDocumentPageMetrics(metrics)) {
            throw new Error('expected sparse metrics');
        }
        metrics.setExact(500_000, {
            widthPoints: 1_200,
            heightPoints: 800,
            rotation: 0,
        });
        const getMetric = vi.spyOn(metrics, 'get');
        for (const availableWidth of [800, 1_000]) {
            const layouts = resolveDocumentPageDisplayLayoutsBounded(metrics, 800, availableWidth, 1, 'fit-width', true);
            // One scale for the document: the widest page fits, the others are half its width.
            expect(layouts[499_999]!.width).toBeLessThanOrEqual(availableWidth);
            expect(layouts[0]!.width).toBeCloseTo(layouts[499_999]!.width / 2);
        }
        expect(getMetric.mock.calls.length).toBeLessThan(1_000);
    });

    it('fits a fully measured sparse document to its widest measured page, not the fallback', () => {
        // Sparse only above 20,000 pages.
        const pageCount = 20_001;
        const metrics = createProvisionalDocumentPageMetrics(pageCount, {
            widthPoints: 2_000,
            heightPoints: 800,
            rotation: 0,
        });
        if (!isSparseDocumentPageMetrics(metrics)) {
            throw new Error('expected sparse metrics');
        }
        for (let pageNumber = 1; pageNumber <= pageCount; pageNumber += 1) {
            metrics.setExact(pageNumber, {
                widthPoints: 600,
                heightPoints: 800,
                rotation: 0,
            });
        }
        const fitted = resolveDocumentPageDisplayLayoutsBounded(metrics, 800, 800, 1, 'fit-width', true);
        const paged = resolveDocumentPageDisplayLayoutsBounded(metrics, 800, 800, 1, 'fit-width');
        expect(fitted[0]!.width).toBeCloseTo(paged[0]!.width);
    });
});

describe('page-source logical and physical scroll coordinates', () => {
    it('keeps neighboring pages distinct across segments and the final page reachable', () => {
        const metrics = createProvisionalDocumentPageMetrics(5_010, {
            widthPoints: 600,
            heightPoints: 800,
            rotation: 0,
        });
        const heights = resolveDocumentPageHeightsBounded(resolveDocumentPageDisplayLayoutsBounded(metrics, 650, 900, 10, 'custom'));
        const { layout, pageTops } = buildDocumentPageSourceScrollLayout(heights);
        const viewport = createLayoutPhysicalScrollSession();
        expect(getLayoutContentHeight(layout)).toBe(40_180_220);
        for (const page of [1, 1046, 1047, 2093, 5010]) {
            const pageTop = pageTops[page - 1]!;
            const origin = viewport.place(layout, pageTop - 20, 650);
            const segment = getLayoutPhysicalScrollSegment(layout, origin)!;
            const physicalTop = pageTop - origin;
            expect(page).toBeGreaterThanOrEqual(segment.firstPage);
            expect(page).toBeLessThanOrEqual(segment.lastPage);
            expect(physicalTop).toBeGreaterThanOrEqual(20);
            expect(physicalTop).toBeLessThan(segment.height);
            expect(segment.height).toBeLessThan(PDF_VIEWER_SCROLL_SEGMENT_MAX_HEIGHT + 8020);
            expect(origin + physicalTop).toBe(pageTop);
            if (page > 1) {
                expect(physicalTop - (pageTops[page - 2]! - origin)).toBe(8020);
            }
        }
        // The same logical point survives rebasing in both directions.
        for (const top of [8_388_000, 8_389_000, 8_000_000, 0]) {
            const origin = viewport.place(layout, top, 650);
            expect(origin + (top - origin)).toBe(top);
            expect(top - origin).toBeGreaterThanOrEqual(0);
            expect(top - origin + 650).toBeLessThanOrEqual(getLayoutPhysicalScrollSegment(layout, origin)!.height);
        }
        expect(viewport.place(null, 0, 650)).toBe(0);
    });
});

describe('document page-source render concurrency cap', () => {
    it('bounds concurrent page-source preview demand by performance profile and host hardware', () => {
        const GIB = 1024 ** 3;
        expect(resolveDocumentPageSourceRenderConcurrency({ tier: 'low', lowCpu: true, lowMemory: true })).toBe(1);
        expect(resolveDocumentPageSourceRenderConcurrency({ tier: 'high', lowCpu: true, lowMemory: false })).toBe(1);
        expect(resolveDocumentPageSourceRenderConcurrency({ tier: 'medium', lowCpu: false, lowMemory: true })).toBe(1);
        expect(
            resolveDocumentPageSourceRenderConcurrency(
                { tier: 'high', lowCpu: false, lowMemory: false },
                { logicalCpus: 2, totalRamBytes: 16 * GIB },
            ),
        ).toBe(1);
        expect(
            resolveDocumentPageSourceRenderConcurrency(
                { tier: 'high', lowCpu: false, lowMemory: false },
                { logicalCpus: 8, totalRamBytes: 8 * GIB },
            ),
        ).toBe(1);
        expect(
            resolveDocumentPageSourceRenderConcurrency(
                { tier: 'medium', lowCpu: false, lowMemory: false },
                { logicalCpus: 4, totalRamBytes: 16 * GIB },
            ),
        ).toBe(2);
        expect(
            resolveDocumentPageSourceRenderConcurrency(
                { tier: 'high', lowCpu: false, lowMemory: false },
                { logicalCpus: 8, totalRamBytes: 16 * GIB },
            ),
        ).toBe(2);
    });
});
