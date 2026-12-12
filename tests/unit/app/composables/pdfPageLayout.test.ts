import { describe, expect, it } from 'vitest';
import {
    buildPageLayoutMetrics,
    getLayoutContentHeight,
    getLayoutPageHeight,
    getLayoutPageTop,
    getLayoutRowHeight,
    normalizePageMetrics,
    projectPdfPageMetricForView,
    PDF_PAGE_METRICS_DENSE_LIMIT,
} from '@app/modules/document-viewer/public';
import { isSparsePageMetricCollection } from '@app/modules/document-viewer/layout/normalizePageMetrics';
import { getLeadingSpacerHeightForPage, getTrailingSpacerHeightForPage } from '@app/modules/pdf-viewer/engine/pdfPageLayout';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import { requirePageIndex } from '@contracts/pageNumbers';

describe('pdfPageLayout', () => {
    it('builds per-page tops from variable page heights', () => {
        const layout = buildPageLayoutMetrics({
            pageMetrics: [
                {
                    width: 400,
                    height: 100,
                },
                {
                    width: 300,
                    height: 200,
                },
                {
                    width: 500,
                    height: 120,
                },
            ],
            totalPages: 3,
            viewMode: 'single',
            scale: 2,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        });

        expect(layout).not.toBeNull();
        expect(layout && layout.base.pageHeights.map((_height, index) => getLayoutPageTop(layout, requirePageIndex(index)))).toEqual([
            20, 240, 660,
        ]);
        expect(layout && layout.base.pageHeights.map((_height, index) => getLayoutPageHeight(layout, requirePageIndex(index)))).toEqual([
            200, 400, 240,
        ]);
    });

    it('groups facing pages into spread rows and keeps row spacer math aligned', () => {
        const layout = buildPageLayoutMetrics({
            pageMetrics: [
                {
                    width: 300,
                    height: 100,
                },
                {
                    width: 280,
                    height: 140,
                },
                {
                    width: 320,
                    height: 120,
                },
                {
                    width: 260,
                    height: 160,
                },
                {
                    width: 240,
                    height: 110,
                },
            ],
            totalPages: 5,
            viewMode: 'facing',
            scale: 1,
            gap: 20,
            paddingTop: 20,
            paddingBottom: 20,
        });

        expect(layout).not.toBeNull();
        expect(layout && layout.base.pageHeights.map((_height, index) => getLayoutPageTop(layout, requirePageIndex(index)))).toEqual([
            20, 20, 180, 180, 360,
        ]);
        expect(layout?.base.pageRowIndices).toEqual([0, 0, 1, 1, 2]);
        expect(layout?.base.rowStartPages).toEqual([1, 3, 5]);
        expect(layout?.base.rowEndPages).toEqual([2, 4, 5]);
        expect(layout && layout.base.rowHeights.map((_height, index) => getLayoutRowHeight(layout, index))).toEqual([140, 160, 110]);
        expect(layout && getLayoutContentHeight(layout)).toBe(490);
        expect(getLeadingSpacerHeightForPage(layout!, 3)).toBe(140);
        expect(getTrailingSpacerHeightForPage(layout!, 2)).toBe(290);
    });

    it('estimates missing page metrics from nearest known pages instead of the widest fallback', () => {
        const sparseMetrics: IPdfPageMetric[] = [];
        sparseMetrics[0] = {
            width: 300,
            height: 500,
        };
        sparseMetrics[3] = {
            width: 320,
            height: 520,
        };

        expect(
            normalizePageMetrics({
                pageMetrics: sparseMetrics,
                totalPages: 5,
                fallbackWidth: 1200,
                fallbackHeight: 1600,
            }),
        ).toEqual([
            {
                width: 300,
                height: 500,
            },
            {
                width: 300,
                height: 500,
            },
            {
                width: 320,
                height: 520,
            },
            {
                width: 320,
                height: 520,
            },
            {
                width: 320,
                height: 520,
            },
        ]);
    });

    it('projects layout dimensions for view rotation without changing source metrics', () => {
        const sourceMetric = {
            width: 600,
            height: 800,
            rotation: 90,
            userUnit: 2,
        } satisfies IPdfPageMetric;

        expect(projectPdfPageMetricForView(sourceMetric, 90)).toEqual({
            width: 800,
            height: 600,
            rotation: 90,
            userUnit: 2,
        });
        expect(projectPdfPageMetricForView(sourceMetric, 270)).toEqual({
            width: 800,
            height: 600,
            rotation: 90,
            userUnit: 2,
        });
        expect(projectPdfPageMetricForView(sourceMetric, 180)).toEqual(sourceMetric);
        expect(sourceMetric).toEqual({
            width: 600,
            height: 800,
            rotation: 90,
            userUnit: 2,
        });
    });

    it('keeps sparse metric range sums aligned at nearest-page boundaries', () => {
        const totalPages = 100_001;
        const source: IPdfPageMetric[] = [];
        source[0] = {
            width: 300,
            height: 500,
        };
        source[7] = {
            width: 500,
            height: 800,
        };
        source[100_000] = {
            width: 320,
            height: 600,
        };
        const normalized = normalizePageMetrics({
            pageMetrics: source,
            totalPages,
            fallbackWidth: 640,
            fallbackHeight: 920,
        });
        if (!isSparsePageMetricCollection(normalized)) {
            throw new Error('Failed to create sparse page metrics');
        }
        for (const dimension of ['width', 'height'] as const) {
            for (const [start, end] of [
                [0, 0],
                [0, 10],
                [3, 11],
                [50_000, 50_010],
                [99_990, totalPages],
                [-10, 4],
                [totalPages, 0],
            ]) {
                const boundedStart = Math.max(0, start!);
                const boundedEnd = Math.max(boundedStart, Math.min(totalPages, end!));
                let sum = 0;
                for (let index = boundedStart; index < boundedEnd; index += 1) {
                    sum += normalized[index]![dimension];
                }
                expect(normalized.estimateRange(start!, end!, dimension)).toBe(sum);
            }
        }
    });

    it.each(['facing', 'facing-first-single'] as const)('keeps sparse %s row prefixes aligned across mixed boundary rows', (viewMode) => {
        const totalPages = PDF_PAGE_METRICS_DENSE_LIMIT + 1;
        for (const nextKnownIndex of [5, 7]) {
            const source: IPdfPageMetric[] = [];
            source[0] = {
                width: 600,
                height: 1_000,
            };
            source[nextKnownIndex] = {
                width: 600,
                height: 500,
            };
            const normalized = normalizePageMetrics({
                pageMetrics: source,
                totalPages,
                fallbackWidth: 600,
                fallbackHeight: 1_000,
            });
            const layout = buildPageLayoutMetrics({
                pageMetrics: normalized,
                totalPages,
                viewMode,
                scale: 1.25,
                gap: 20,
                paddingTop: 12,
                paddingBottom: 16,
            });
            if (!layout) {
                throw new Error('Failed to create sparse facing layout');
            }

            const expectedTops = new Map<number, number>();
            const queryPages = new Set([totalPages - 1, 1_024, 512, 0, 4]);
            let top = 12;
            for (let start = 0; start < totalPages;) {
                const end = Math.min(totalPages, start + (viewMode === 'facing-first-single' && start === 0 ? 1 : 2));
                let height = 0;
                for (let page = start; page < end; page += 1) {
                    // Direct nearest-page distances, independent of layout run boundaries.
                    height = Math.max(height, page <= Math.abs(page - nextKnownIndex) ? 1_000 : 500);
                    if (queryPages.has(page)) {
                        expectedTops.set(page, top);
                    }
                }
                top += height * 1.25 + 20;
                start = end;
            }
            const contentHeight = top - 20 + 16;
            expect(getLayoutContentHeight(layout)).toBe(contentHeight);
            for (const page of queryPages) {
                expect(getLayoutPageTop(layout, requirePageIndex(page))).toBe(expectedTops.get(page));
            }
            expect(getLayoutContentHeight(layout)).toBe(contentHeight);
        }
    });
});
