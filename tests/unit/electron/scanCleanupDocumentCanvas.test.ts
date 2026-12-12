import { describe, expect, it } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import type {
    IScanCleanupOptions,
    IScanCleanupPageOverride,
    TScanCleanupLayoutByPage,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    addScanCleanupDocumentCanvasObservedPage,
    addScanCleanupDocumentCanvasPage,
    createScanCleanupDocumentCanvasAccumulator,
    resolveScanCleanupCanvasFitScale,
    resolveScanCleanupDocumentCanvas,
    resolveScanCleanupDocumentCanvasFromAccumulator,
    resolveScanCleanupProvisionalDocumentCanvasFromAccumulator,
    resolveMatchedCanvasResamplePagesFromStore,
    resolveScanCleanupMatchedCanvasPlacement,
    resolveScanCleanupOutputPageRect,
    resolveScanCleanupProvisionalDocumentCanvas,
    resolveScanCleanupMatchedSizeReviewFromAccumulator,
    resolveScanCleanupPreviewCanvasPlan,
    SCAN_CLEANUP_LOSSLESS_CANVAS_GRID_DPI,
} from '@evb/scan-cleanup/core/policy/documentCanvas';
import type { IScanCleanupDetectionResult, IScanCleanupPagePlanEvidence } from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IPdfPageSizeStore, IPdfPageSize } from '@electron/pdf/pdfPageSizes';
import type { IRunScanCleanupPipelineRequest } from '@evb/scan-cleanup/core/types';
import { createMemoryScanCleanupDetectionResultStore } from '@evb/scan-cleanup/core/createMemoryScanCleanupDetectionResultStore';
import {
    buildScanCleanupCanvasAccumulator,
    planScanCleanupRunQuality,
    resolveScanCleanupPreviewCanvasLeafEvidence,
} from '@evb/scan-cleanup/core/scanCleanupConversionPlan';

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'bw',
    readingOrder: 'ltr',
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 5,
        topMm: 5,
        rightMm: 5,
        bottomMm: 5,
    },
    despeckle: true,
    skipBlankPages: false,
    pageOverrides: {},
};

function page(value: Partial<IPdfPageSize> & Pick<IPdfPageSize, 'pageNumber'>): IPdfPageSize {
    return {
        xPoints: 0,
        yPoints: 0,
        widthPoints: 612,
        heightPoints: 792,
        rotation: 0,
        ...value,
    };
}

function override(value: Partial<IScanCleanupPageOverride>): IScanCleanupPageOverride {
    return {
        rotationDegrees: 0,
        layoutOverride: 'auto',
        excluded: false,
        manualSplit: null,
        ...value,
    };
}

// A landscape sheet carrying two book pages, which is what a spread scan is.
const spread = page({
    pageNumber: 1,
    widthPoints: 1_224,
    heightPoints: 792,
});

describe('scan cleanup document canvas', () => {
    describe('bounded accumulator', () => {
        it('keeps an all-unknown or partially observed document on whole sheets', () => {
            const pages = [
                page({
                    pageNumber: 1,
                    widthPoints: 400,
                    heightPoints: 200,
                }),
                page({
                    pageNumber: 2,
                    widthPoints: 200,
                    heightPoints: 200,
                }),
            ];
            const accumulator = createScanCleanupDocumentCanvasAccumulator();
            for (const pageSize of pages) {
                addScanCleanupDocumentCanvasPage(accumulator, pageSize, options);
            }

            const legacyCanvas = resolveScanCleanupDocumentCanvas(pages, 150, options, {});
            expect(resolveScanCleanupDocumentCanvasFromAccumulator(accumulator, 150, options)).toEqual(legacyCanvas);

            addScanCleanupDocumentCanvasObservedPage(accumulator, pages[0]!, options, 'two-page-spread');
            expect(resolveScanCleanupDocumentCanvasFromAccumulator(accumulator, 150, options)).toEqual(legacyCanvas);
        });
    });

    it.each([0, Number.NaN])('falls back to output dimensions for an invalid intrinsic width (%s)', (intrinsicRasterWidthPx) => {
        expect(
            resolveScanCleanupMatchedCanvasPlacement({
                outputWidthPx: 100,
                outputHeightPx: 80,
                intrinsicRasterWidthPx,
                intrinsicRasterHeightPx: 40,
                placementOffsetXPx: 0,
                placementOffsetYPx: 0,
            }),
        ).toMatchObject({
            intrinsicRasterWidthPx: 100,
            intrinsicRasterHeightPx: 40,
            matchScaleX: 1,
            matchScaleY: 2,
        });
    });

    it('takes the rectangle a rotated page is actually presented on', () => {
        // A landscape scan stored as a rotated portrait page is landscape to
        // the reader, and that is the frame the preview and the output carry.
        expect(
            resolveScanCleanupDocumentCanvas(
                [
                    page({ pageNumber: 1 }),
                    page({
                        pageNumber: 2,
                        rotation: 90,
                    }),
                ],
                150,
                options,
            ),
        ).toEqual({
            widthPoints: 792,
            heightPoints: 612,
            widthPx: 1650,
            heightPx: 1275,
        });
    });

    it('places every matched page on the largest rectangle a uniform document carries', () => {
        // The ordinary scan: one paper size throughout, and the canvas is that
        // page — not a width from one page and a height from another.
        expect(
            resolveScanCleanupDocumentCanvas([page({ pageNumber: 1 }), page({ pageNumber: 2 }), page({ pageNumber: 3 })], 150, options),
        ).toEqual({
            widthPoints: 612,
            heightPoints: 792,
            widthPx: 1275,
            heightPx: 1650,
        });
    });

    it('takes an actual page of a mixed-size document rather than inventing one', () => {
        // A4 beside a letter page: the canvas is the larger *actual* rectangle
        // and the other page is scaled onto it, rather than a width from one
        // page and a height from another that no page in the document has.
        expect(
            resolveScanCleanupDocumentCanvas(
                [
                    page({
                        pageNumber: 1,
                        widthPoints: 612,
                        heightPoints: 792,
                    }),
                    page({
                        pageNumber: 2,
                        widthPoints: 595,
                        heightPoints: 842,
                    }),
                ],
                72,
                options,
            ),
        ).toEqual({
            widthPoints: 595,
            heightPoints: 842,
            widthPx: 595,
            heightPx: 842,
        });
    });

    describe('a book with a larger cover', () => {
        // A scanned book: 252 leaves of one paper, a larger cover and an
        // endpaper of its own size, as a scanner at 72 ppi declares them.
        const book = Array.from({ length: 254 }, (_, index) => {
            const pageNumber = index + 1;
            if (pageNumber === 1) {
                return page({
                    pageNumber,
                    widthPoints: 2_912,
                    heightPoints: 4_368,
                });
            }
            if (pageNumber === 2) {
                return page({
                    pageNumber,
                    widthPoints: 2_200,
                    heightPoints: 3_400,
                });
            }
            return page({
                pageNumber,
                widthPoints: 2_060,
                heightPoints: 3_235,
            });
        });
        const leafCanvas = {
            widthPoints: 2_060,
            heightPoints: 3_235,
            widthPx: 2_060,
            heightPx: 3_235,
        };
        const singles: TScanCleanupLayoutByPage = Object.fromEntries(
            book.map((pageSize) => [String(pageSize.pageNumber), 'single-uncut-page'] as const),
        );

        it('normalizes onto the leaves, fitting the cover down instead of blowing every leaf up', () => {
            const canvas = resolveScanCleanupDocumentCanvas(book, 72, options, singles);

            expect(canvas).toEqual(leafCanvas);
            expect(resolveScanCleanupCanvasFitScale(canvas!, book[10]!)).toBe(1);
            expect(resolveScanCleanupCanvasFitScale(canvas!, book[0]!)).toBeCloseTo(2_060 / 2_912, 6);
        });

        it("keeps a scanner's per-leaf crop jitter one paper, sized to its largest leaf", () => {
            const jittered = book.map((pageSize) =>
                pageSize.pageNumber > 2
                    ? {
                          ...pageSize,
                          widthPoints: 2_060 + (pageSize.pageNumber % 5) * 2,
                          heightPoints: 3_235 - (pageSize.pageNumber % 3) * 3,
                      }
                    : pageSize,
            );

            expect(resolveScanCleanupDocumentCanvas(jittered, 72, options, singles)).toMatchObject({
                widthPoints: 2_068,
                heightPoints: 3_235,
            });
        });

        it('finds the leaves even after many other sizes filled the tally first', () => {
            // Seventy one-off sizes arrive before the leaves.
            const oddities = Array.from({ length: 70 }, (_, index) =>
                page({
                    pageNumber: index + 1,
                    widthPoints: 1_000 + index * 40,
                    heightPoints: 1_500 + index * 40,
                }),
            );
            const leaves = Array.from({ length: 300 }, (_, index) =>
                page({
                    pageNumber: index + 71,
                    widthPoints: 2_060,
                    heightPoints: 3_235,
                }),
            );
            const accumulator = createScanCleanupDocumentCanvasAccumulator();
            for (const pageSize of [...oddities, ...leaves]) {
                addScanCleanupDocumentCanvasPage(accumulator, pageSize, options, 'single-uncut-page');
            }

            expect(resolveScanCleanupDocumentCanvasFromAccumulator(accumulator, 72, options, true)).toMatchObject({
                widthPoints: 2_060,
                heightPoints: 3_235,
            });
        });

        it('counts both leaves a split spread produces', () => {
            // Three spreads give six leaves beside two whole sheets of another
            // size: three quarters of the output pages are leaves.
            const sheets = [
                ...[1, 2, 3].map((pageNumber) =>
                    page({
                        pageNumber,
                        widthPoints: 1_224,
                        heightPoints: 792,
                    }),
                ),
                ...[4, 5].map((pageNumber) =>
                    page({
                        pageNumber,
                        widthPoints: 595,
                        heightPoints: 842,
                    }),
                ),
            ];
            const layouts: TScanCleanupLayoutByPage = {
                '1': 'two-page-spread',
                '2': 'two-page-spread',
                '3': 'two-page-spread',
                '4': 'single-uncut-page',
                '5': 'single-uncut-page',
            };

            expect(resolveScanCleanupDocumentCanvas(sheets, 72, options, layouts)).toMatchObject({
                widthPoints: 612,
                heightPoints: 792,
            });
        });

        it('keeps the largest sheet for a document with no paper three quarters of it share', () => {
            const mixed = book.slice(0, 4).map((pageSize, index) =>
                index < 2
                    ? {
                          ...pageSize,
                          widthPoints: 2_912,
                          heightPoints: 4_368,
                      }
                    : pageSize,
            );

            expect(resolveScanCleanupDocumentCanvas(mixed, 72, options, singles)).toMatchObject({
                widthPoints: 2_912,
                heightPoints: 4_368,
            });
        });
    });

    it('answers the same rectangle whatever order the pages arrive in', () => {
        const pages = [
            page({
                pageNumber: 1,
                widthPoints: 595,
                heightPoints: 842,
            }),
            page({
                pageNumber: 2,
                widthPoints: 612,
                heightPoints: 792,
            }),
        ];

        expect(resolveScanCleanupDocumentCanvas(pages, 150, options)).toEqual(
            resolveScanCleanupDocumentCanvas([...pages].reverse(), 150, options),
        );
    });

    it('renders the canvas on the grid the run uses, so every page shares one DPI', () => {
        const preview = resolveScanCleanupDocumentCanvas([page({ pageNumber: 1 })], 150, options);
        const final = resolveScanCleanupDocumentCanvas([page({ pageNumber: 1 })], 400, options);

        expect(preview).toEqual({
            widthPoints: 612,
            heightPoints: 792,
            widthPx: 1275,
            heightPx: 1650,
        });
        // The same rectangle, at the resolution the run renders with.
        expect(final?.widthPoints).toBe(preview?.widthPoints);
        expect(final?.heightPoints).toBe(preview?.heightPoints);
        expect(final?.widthPx).toBe(Math.round((612 / 72) * 400));
        expect(final?.heightPx).toBe(Math.round((792 / 72) * 400));
    });

    it('rounds the grid the way the renderer does, so a page that fits is not resampled', () => {
        // Poppler turns a page rectangle into pixels by rounding up, so a
        // canvas that rounded down would be a pixel narrower than the raster of
        // the very page it was measured from — and every page of the document
        // would be resampled to recover that pixel.
        const canvas = resolveScanCleanupDocumentCanvas(
            [
                page({
                    pageNumber: 1,
                    widthPoints: 100.5,
                    heightPoints: 200.8,
                }),
            ],
            150,
            options,
        );

        expect(canvas).toMatchObject({
            widthPx: 210,
            heightPx: 419,
        });
    });

    it('lowers the shared grid rather than exceeding the guardrails a page has', () => {
        const canvas = resolveScanCleanupDocumentCanvas(
            [
                page({
                    pageNumber: 1,
                    widthPoints: 3_000,
                    heightPoints: 4_000,
                }),
            ],
            1_200,
            options,
        );

        expect(canvas?.widthPoints).toBe(3_000);
        expect(canvas?.heightPoints).toBe(4_000);
        // A bilevel document is normalized onto the bilevel budget, and the
        // grid the plan carries is the grid the engine validates: `maxPixels`
        // is a limit the area may reach and never pass, so no allowance for
        // the row and column rounding up adds is available here.
        expect(canvas!.widthPx * canvas!.heightPx).toBeLessThanOrEqual(160_000_000);
        // Still the same shape, so nothing is distorted by the clamp.
        expect(canvas!.widthPx / canvas!.heightPx).toBeCloseTo(3 / 4, 3);
    });

    it('never rounds the shared grid past the largest dimension the engine accepts', () => {
        // A page long and thin enough that the dimension guardrail, not the
        // pixel budget, is what bounds it: the resolution lands exactly on the
        // limit, and rounding a rectangle up from exactly the limit is the one
        // way a plan measured to fit produces a grid that does not.
        const canvas = resolveScanCleanupDocumentCanvas(
            [
                page({
                    pageNumber: 1,
                    widthPoints: 2_419,
                    heightPoints: 71,
                }),
            ],
            1_200,
            options,
        );

        expect(canvas?.widthPx).toBe(40_000);
        expect(canvas!.widthPx).toBeLessThanOrEqual(40_000);
        expect(canvas!.heightPx).toBeLessThanOrEqual(40_000);
    });

    it.each([
        { widthPoints: 3_000, heightPoints: 72, widthPx: 40_000, heightPx: 960 },
        { widthPoints: 72, heightPoints: 3_000, widthPx: 960, heightPx: 40_000 },
    ])(
        'preserves the grid scale when capping a $widthPoints × $heightPoints pt sheet',
        ({ widthPoints, heightPoints, widthPx, heightPx }) => {
            expect(resolveScanCleanupDocumentCanvas([page({ pageNumber: 1, widthPoints, heightPoints })], 1_200, options)).toEqual({
                widthPoints,
                heightPoints,
                widthPx,
                heightPx,
            });
        },
    );

    it.each([
        { widthPoints: 72, heightPoints: 72, budget: 6, widthPx: 3, heightPx: 2 },
        { widthPoints: 0.1, heightPoints: 10, budget: 5, widthPx: 1, heightPx: 5 },
        { widthPoints: 10, heightPoints: 0.5, budget: 5, widthPx: 5, heightPx: 1 },
    ])(
        'fits a $widthPoints × $heightPoints pt sheet to exactly $budget pixels',
        ({ widthPoints, heightPoints, budget, widthPx, heightPx }) => {
            expect(
                resolveScanCleanupDocumentCanvas([page({ pageNumber: 1, widthPoints, heightPoints })], 72, options, undefined, budget),
            ).toEqual({ widthPoints, heightPoints, widthPx, heightPx });
        },
    );

    describe('spreads', () => {
        it('measures the half sheet a split spread actually produces', () => {
            // Two book pages on one sheet become two pages of half its width.
            // Measuring the sheet would put each half on a canvas it fills
            // halfway and double the width of the document.
            expect(
                resolveScanCleanupDocumentCanvas([spread], 150, {
                    ...options,
                    layoutMode: 'force-two-page',
                }),
            ).toEqual({
                widthPoints: 612,
                heightPoints: 792,
                widthPx: 1275,
                heightPx: 1650,
            });
        });

        it('measures an automatic page from the layout the caller has observed', () => {
            const pages = [
                spread,
                page({
                    pageNumber: 2,
                    widthPoints: 1_224,
                    heightPoints: 792,
                }),
            ];
            const detectedSpreads: TScanCleanupLayoutByPage = {
                '1': 'two-page-spread',
                '2': 'two-page-spread',
            };

            expect(resolveScanCleanupDocumentCanvas(pages, 150, options, detectedSpreads)).toMatchObject({
                widthPoints: 612,
                heightPoints: 792,
            });
            // A sheet that carries one page keeps the whole sheet.
            expect(
                resolveScanCleanupDocumentCanvas(pages, 150, options, {
                    '1': 'single-uncut-page',
                    '2': 'single-uncut-page',
                }),
            ).toMatchObject({
                widthPoints: 1_224,
                heightPoints: 792,
            });
        });

        it('keeps the whole sheet for a page detection has not classified', () => {
            const pages = [
                spread,
                page({
                    pageNumber: 2,
                    widthPoints: 1_224,
                    heightPoints: 792,
                }),
            ];

            // Nothing is known: no page is assumed to be cut, which never
            // shrinks anyone's content.
            expect(resolveScanCleanupDocumentCanvas(pages, 150, options, {})).toMatchObject({ widthPoints: 1_224 });
            // One page came back a spread and the other has not come back at
            // all. Taking the first page's answer for the second would halve
            // the rectangle on the strength of a classification that says
            // nothing about it — and every page of the document that is not a
            // spread would then be placed at half the document's scale. The
            // sheet is measured as the sheet it is; a page that later turns
            // out to be a spread is padded, never shrunk, and the run reports
            // that it had to measure that way.
            expect(resolveScanCleanupDocumentCanvas(pages, 150, options, { '1': 'two-page-spread' })).toMatchObject({ widthPoints: 1_224 });
        });

        it('builds a provisional preview canvas only from pages whose layout is known', () => {
            const pages = [
                spread,
                page({
                    pageNumber: 2,
                    widthPoints: 1_224,
                    heightPoints: 792,
                }),
                page({
                    pageNumber: 3,
                    widthPoints: 1_224,
                    heightPoints: 792,
                }),
            ];

            expect(resolveScanCleanupProvisionalDocumentCanvas(pages, 150, options, {})).toBeNull();
            expect(resolveScanCleanupProvisionalDocumentCanvas(pages, 150, options, { '1': 'two-page-spread' })).toMatchObject({
                widthPoints: 612,
                heightPoints: 792,
            });
            // An interim single-page outlier cannot resize every known spread
            // leaf. A tie is resolved by the earliest observed cohort, and a
            // later spread makes that cohort the clear document majority.
            expect(
                resolveScanCleanupProvisionalDocumentCanvas(pages, 150, options, {
                    '1': 'two-page-spread',
                    '2': 'single-uncut-page',
                }),
            ).toMatchObject({
                widthPoints: 612,
                heightPoints: 792,
            });
            expect(
                resolveScanCleanupProvisionalDocumentCanvas(pages, 150, options, {
                    '1': 'two-page-spread',
                    '2': 'single-uncut-page',
                    '3': 'two-page-spread',
                }),
            ).toMatchObject({
                widthPoints: 612,
                heightPoints: 792,
            });
            // Once reconciliation is complete, every output page votes: two
            // split spreads give four leaves beside one landscape single, so
            // the leaves hold the paper and the single is fitted onto it.
            expect(
                resolveScanCleanupProvisionalDocumentCanvas(
                    pages,
                    150,
                    options,
                    {
                        '1': 'two-page-spread',
                        '2': 'single-uncut-page',
                        '3': 'two-page-spread',
                    },
                    true,
                ),
            ).toMatchObject({
                widthPoints: 612,
                heightPoints: 792,
            });
            // Half leaves and half whole sheets is a genuinely mixed document,
            // and its authoritative canvas grows to the largest sheet.
            expect(
                resolveScanCleanupProvisionalDocumentCanvas(
                    pages,
                    150,
                    options,
                    {
                        '1': 'two-page-spread',
                        '2': 'single-uncut-page',
                        '3': 'single-uncut-page',
                    },
                    true,
                ),
            ).toMatchObject({
                widthPoints: 1_224,
                heightPoints: 792,
            });
            // A manual single-page choice is already authoritative while
            // automatic reconciliation is still running: it votes with the
            // known spreads, whose four leaves still hold the paper.
            expect(
                resolveScanCleanupProvisionalDocumentCanvas(
                    pages,
                    150,
                    {
                        ...options,
                        pageOverrides: { '2': override({ layoutOverride: 'single' }) },
                    },
                    {
                        '1': 'two-page-spread',
                        '3': 'two-page-spread',
                    },
                ),
            ).toMatchObject({
                widthPoints: 612,
                heightPoints: 792,
            });
            // Explicit layout is evidence before detection starts.
            expect(
                resolveScanCleanupProvisionalDocumentCanvas(pages, 150, {
                    ...options,
                    layoutMode: 'force-two-page',
                }),
            ).toMatchObject({
                widthPoints: 612,
                heightPoints: 792,
            });
        });

        it('puts a spread half and a page scanned on its own on the same rectangle', () => {
            // The same book scanned two ways: spreads plus a cover sheet that
            // carries a single page. Both produce the same paper.
            expect(
                resolveScanCleanupDocumentCanvas(
                    [
                        spread,
                        page({
                            pageNumber: 2,
                            widthPoints: 612,
                            heightPoints: 792,
                        }),
                    ],
                    150,
                    options,
                    {
                        '1': 'two-page-spread',
                        '2': 'single-uncut-page',
                    },
                ),
            ).toMatchObject({
                widthPoints: 612,
                heightPoints: 792,
            });
        });

        it('divides the presented width, not the stored one', () => {
            // A spread stored as a rotated portrait page is a landscape sheet
            // to the reader, and it is cut along the width the reader sees.
            expect(
                resolveScanCleanupOutputPageRect(
                    page({
                        pageNumber: 1,
                        widthPoints: 792,
                        heightPoints: 1_224,
                        rotation: 90,
                    }),
                    2,
                ),
            ).toEqual({
                widthPoints: 612,
                heightPoints: 792,
            });
        });
    });

    it('measures the whole document even when a run cleans part of it', () => {
        const pages = [
            page({
                pageNumber: 1,
                widthPoints: 612,
                heightPoints: 792,
            }),
            page({
                pageNumber: 2,
                widthPoints: 842,
                heightPoints: 1_191,
            }),
        ];

        // The largest page is excluded, so it is not on the sheet and does not
        // decide its size.
        expect(
            resolveScanCleanupDocumentCanvas(pages, 72, {
                ...options,
                pageOverrides: { '2': override({ excluded: true }) },
            }),
        ).toMatchObject({
            widthPoints: 612,
            heightPoints: 792,
        });
        // A page the run was not asked to clean still belongs to the document,
        // so cleaning one page produces a page of the same size a full run
        // would have produced. The scope is not an input here at all.
        expect(resolveScanCleanupDocumentCanvas(pages, 72, options)).toMatchObject({
            widthPoints: 842,
            heightPoints: 1_191,
        });
    });

    it('answers null for a document whose geometry cannot be read', () => {
        expect(resolveScanCleanupDocumentCanvas([], 150, options)).toBeNull();
        expect(resolveScanCleanupDocumentCanvas([page({ pageNumber: 1 })], 0, options)).toBeNull();
        // And for one that produces no pages at all.
        expect(
            resolveScanCleanupDocumentCanvas([page({ pageNumber: 1 })], 150, {
                ...options,
                pageOverrides: { '1': override({ excluded: true }) },
            }),
        ).toBeNull();
    });

    describe('one leaf geometry for preview and export', () => {
        // Pages 2 and 3 run past their CropBox, so detection measured them on
        // their wider MediaBox; page 1 is a spread only detection knows about.
        const leaves = [
            page({ pageNumber: 1, widthPoints: 1_224, heightPoints: 792 }),
            page({ pageNumber: 2, widthPoints: 560, heightPoints: 740, mediaWidthPoints: 700, mediaHeightPoints: 900 }),
            page({ pageNumber: 3, widthPoints: 560, heightPoints: 740, mediaWidthPoints: 700, mediaHeightPoints: 900 }),
        ];
        const detected = (
            pageNumber: number,
            classification: 'single-uncut-page' | 'two-page-spread',
            mediaBox = false,
        ): IScanCleanupDetectionResult => ({
            pageNumber: requirePageNumber(pageNumber),
            classification,
            confidence: 1,
            cutterXPx: null,
            tier1Verdict: classification,
            reconciled: true,
            clusterAgreement: 1,
            documentPrior: null,
            ...(mediaBox
                ? {
                      sourcePageMetadata: {
                          pageNumber: requirePageNumber(pageNumber),
                          xPoints: 0,
                          yPoints: 0,
                          widthPoints: 700,
                          heightPoints: 900,
                          rotation: 0 as const,
                          sourceDpi: 300,
                          renderBox: 'mediabox' as const,
                      },
                  }
                : {}),
        });
        const pageSizeStore: IPdfPageSizeStore = {
            pageCount: leaves.length,
            getPage: async (pageNumber) => leaves[pageNumber - 1]!,
            readRange: async (first, lastExclusive) => leaves.slice(first - 1, lastExclusive - 1),
            forEachChunk: async (onChunk) =>
                onChunk({ pageCount: leaves.length, chunkIndex: 0, firstPageNumber: 1, offset: 0, byteLength: 0, pages: leaves }),
            close: async () => undefined,
        };

        it.each([true, false])('resolves the canvas export plans on, with crop %s', async (crop) => {
            const matchedOptions: IScanCleanupOptions = { ...options, crop, outputMode: 'grayscale' };
            const detectionResultStore = createMemoryScanCleanupDetectionResultStore(leaves.length);
            await detectionResultStore.append(detected(1, 'two-page-spread'));
            await detectionResultStore.append(detected(2, 'single-uncut-page', true));
            await detectionResultStore.append(detected(3, 'single-uncut-page', true));
            const signal = new AbortController().signal;
            const exported = await planScanCleanupRunQuality({
                request: {
                    sourcePdfPath: '/book.pdf',
                    outputPdfPath: '/book-clean.pdf',
                    options: matchedOptions,
                    detectionResultStore,
                } as IRunScanCleanupPipelineRequest,
                documentPageCount: leaves.length,
                pageSizeStore,
                rasterSource: { detected: true, getPageRaster: async () => ({ dpi: 300, width: 2_550, height: 3_300 }) },
                rasterDetectionAvailable: true,
                signal,
                warn: () => undefined,
                warnEvent: () => undefined,
            });
            // The preview carries none of the detected layouts itself.
            const previewAccumulator = await buildScanCleanupCanvasAccumulator(
                leaves,
                resolveScanCleanupPreviewCanvasLeafEvidence({ options: matchedOptions }, true),
                detectionResultStore,
                signal,
            );
            const exportCanvas = exported.documentCanvas;
            if (exportCanvas === null) {
                throw new Error('expected a matched canvas');
            }
            // The broadened leaves set the paper: no cohort holds three quarters.
            expect(exportCanvas).toMatchObject({ widthPoints: 700, heightPoints: 900 });
            // A 300 DPI grayscale document renders its canvas at 300 DPI.
            expect(resolveScanCleanupDocumentCanvasFromAccumulator(previewAccumulator, 300, matchedOptions, true)).toEqual(exportCanvas);
            expect(
                resolveScanCleanupPreviewCanvasPlan({
                    accumulator: previewAccumulator,
                    previewDpi: 150,
                    pagePreviewRenderDpi: 150,
                    options: matchedOptions,
                    layoutEvidenceComplete: true,
                }).documentCanvas,
            ).toMatchObject({ widthPoints: exportCanvas.widthPoints, heightPoints: exportCanvas.heightPoints });
        });
    });

    describe('lossless pages that cannot keep their pixels', () => {
        const losslessOptions = {
            ...options,
            crop: false,
            preserveOriginalQuality: true,
        };
        const mixedScale = [
            page({ pageNumber: 1 }),
            page({
                pageNumber: 2,
                widthPoints: 306,
                heightPoints: 396,
            }),
        ];

        it('plans resampling from the detected layout the canvas was built on', async () => {
            // A spread whose detected leaves make the canvas: nothing needs scaling.
            const spread = page({
                pageNumber: 1,
                widthPoints: 1_224,
                heightPoints: 792,
            });
            const layoutByPage = { '1': 'two-page-spread' as const };
            const canvas = resolveScanCleanupDocumentCanvas([spread], SCAN_CLEANUP_LOSSLESS_CANVAS_GRID_DPI, losslessOptions, layoutByPage);
            if (canvas === null) {
                throw new Error('expected a matched canvas');
            }
            const store: IPdfPageSizeStore = {
                pageCount: 1,
                getPage: async () => spread,
                readRange: async () => [spread],
                forEachChunk: async (onChunk) =>
                    onChunk({
                        pageCount: 1,
                        chunkIndex: 0,
                        firstPageNumber: 1,
                        offset: 0,
                        byteLength: 0,
                        pages: [spread],
                    }),
                close: async () => undefined,
            };
            const plan = (readLayouts?: () => Promise<typeof layoutByPage>) =>
                resolveMatchedCanvasResamplePagesFromStore({
                    pageSizeStore: store,
                    documentPageCount: 1,
                    canvas,
                    options: losslessOptions,
                    rasterSource: {
                        detected: true,
                        getPageRaster: async () => ({
                            dpi: 300,
                            width: 5_100,
                            height: 3_300,
                        }),
                    },
                    rasterDetectionAvailable: true,
                    ...(readLayouts ? { readLayouts } : {}),
                });

            await expect(plan(async () => layoutByPage)).resolves.toEqual([]);
            // Without the layout the whole sheet is measured against a leaf.
            await expect(plan()).resolves.toEqual([1]);
        });

        it('validates order and total page count while planning from a store', async () => {
            const canvas = resolveScanCleanupDocumentCanvas(mixedScale, SCAN_CLEANUP_LOSSLESS_CANVAS_GRID_DPI, losslessOptions);
            if (canvas === null) {
                throw new Error('expected a matched canvas');
            }
            const createPageSizeStore = (pages: readonly IPdfPageSize[]): IPdfPageSizeStore => ({
                pageCount: 2,
                getPage: async (pageNumber) => pages[pageNumber - 1] ?? pages[0]!,
                readRange: async () => [...pages],
                forEachChunk: async (onChunk) =>
                    onChunk({
                        pageCount: 2,
                        chunkIndex: 0,
                        firstPageNumber: 1,
                        offset: 0,
                        byteLength: 0,
                        pages: [...pages],
                    }),
                close: async () => undefined,
            });
            const rasterSource = {
                detected: true,
                getPageRaster: async () => ({
                    dpi: 300,
                    width: 2_550,
                    height: 3_300,
                }),
            };

            await expect(
                resolveMatchedCanvasResamplePagesFromStore({
                    pageSizeStore: createPageSizeStore([mixedScale[0]!, mixedScale[1]!]),
                    documentPageCount: 2,
                    canvas,
                    options: losslessOptions,
                    rasterSource,
                    rasterDetectionAvailable: true,
                }),
            ).resolves.toEqual([2]);

            await expect(
                resolveMatchedCanvasResamplePagesFromStore({
                    pageSizeStore: createPageSizeStore([mixedScale[1]!, mixedScale[0]!]),
                    documentPageCount: 2,
                    canvas,
                    options: losslessOptions,
                    rasterSource,
                    rasterDetectionAvailable: true,
                }),
            ).rejects.toThrow('Scan cleanup page-size store returned page 2 where page 1 was expected');
            await expect(
                resolveMatchedCanvasResamplePagesFromStore({
                    pageSizeStore: createPageSizeStore([mixedScale[0]!]),
                    documentPageCount: 2,
                    canvas,
                    options: losslessOptions,
                    rasterSource,
                    rasterDetectionAvailable: true,
                }),
            ).rejects.toThrow('Scan cleanup page-size store returned 1 pages for 2 document pages');
            await expect(
                resolveMatchedCanvasResamplePagesFromStore({
                    pageSizeStore: createPageSizeStore([mixedScale[0]!, mixedScale[1]!, page({ pageNumber: 3 })]),
                    documentPageCount: 2,
                    canvas,
                    options: losslessOptions,
                    rasterSource,
                    rasterDetectionAvailable: true,
                }),
            ).rejects.toThrow('Scan cleanup page-size store returned 3 pages for 2 document pages');
        });
    });

    describe('cropped matched page size', () => {
        const croppedOptions: IScanCleanupOptions = {
            ...options,
            crop: true,
            matchPageSize: true,
            marginsMm: {
                leftMm: 2,
                topMm: 2,
                rightMm: 2,
                bottomMm: 2,
            },
        };
        const marginPt = (4 * 72) / 25.4;

        it('matches resulting cropped page size to the largest crop plus margins instead of original paper', () => {
            const pages = [
                page({
                    pageNumber: 1,
                    widthPoints: 513.12,
                    heightPoints: 683.04,
                }),
                page({
                    pageNumber: 2,
                    widthPoints: 513.12,
                    heightPoints: 683.04,
                }),
                page({
                    pageNumber: 3,
                    widthPoints: 513.12,
                    heightPoints: 683.04,
                }),
            ];
            const layoutByPage: TScanCleanupLayoutByPage = {
                '1': 'single-uncut-page',
                '2': 'single-uncut-page',
                '3': 'single-uncut-page',
            };
            // Page 1: narrow title page; page 2: blank; page 3: full body page.
            const evidenceByPage = {
                '1': {
                    pageNumber: requirePageNumber(1),
                    rotationDegrees: 0 as const,
                    layoutClassification: 'single-uncut-page' as const,
                    outputs: {
                        full: {
                            contentBox: {
                                xNormalized: 0.3,
                                yNormalized: 0.1,
                                widthNormalized: 0.4,
                                heightNormalized: 0.75,
                                rotationDegrees: 0 as const,
                            },
                        },
                    },
                },
                '2': {
                    pageNumber: requirePageNumber(2),
                    rotationDegrees: 0 as const,
                    layoutClassification: 'single-uncut-page' as const,
                    outputs: {},
                },
                '3': {
                    pageNumber: requirePageNumber(3),
                    rotationDegrees: 0 as const,
                    layoutClassification: 'single-uncut-page' as const,
                    outputs: {
                        full: {
                            contentBox: {
                                xNormalized: 0.16,
                                yNormalized: 0.08,
                                widthNormalized: 0.68,
                                heightNormalized: 0.84,
                                rotationDegrees: 0 as const,
                            },
                        },
                    },
                },
            };

            const canvas = resolveScanCleanupDocumentCanvas(pages, 150, croppedOptions, layoutByPage, undefined, evidenceByPage);
            expect(canvas).not.toBeNull();
            expect(canvas!.widthPoints).toBeCloseTo(513.12 * 0.68 + marginPt, 4);
            expect(canvas!.heightPoints).toBeCloseTo(683.04 * 0.84 + marginPt, 4);
            expect(canvas!.widthPoints).toBeLessThan(513.12);
            expect(canvas!.heightPoints).toBeLessThan(683.04);
        });

        it('lets a genuine picture set either axis after the rail is absent from the body crop', () => {
            const sheets = Array.from({ length: 6 }, (_, index) =>
                page({
                    pageNumber: index + 1,
                    widthPoints: 500,
                    heightPoints: 600,
                }),
            );
            const layouts: TScanCleanupLayoutByPage = Object.fromEntries(
                sheets.map(({ pageNumber }) => [pageNumber, 'single-uncut-page'] as const),
            );
            const makeEvidence = (bodyHeight: number, pictureWidth: number, pictureHeight: number) =>
                Object.fromEntries(
                    sheets.map(({ pageNumber }) => [
                        pageNumber,
                        {
                            pageNumber: requirePageNumber(pageNumber),
                            rotationDegrees: 0 as const,
                            layoutClassification: 'single-uncut-page' as const,
                            outputs: {
                                full: {
                                    contentBox: {
                                        xNormalized: 0.05,
                                        yNormalized: bodyHeight >= 0.9 ? 0 : 0.05,
                                        widthNormalized: pageNumber === 6 ? pictureWidth : 0.68,
                                        heightNormalized: pageNumber === 6 ? pictureHeight : bodyHeight,
                                        rotationDegrees: 0 as const,
                                    },
                                },
                            },
                        },
                    ]),
                );
            const canvas = (bodyHeight: number, pictureWidth: number, pictureHeight: number) =>
                resolveScanCleanupDocumentCanvas(
                    sheets,
                    150,
                    croppedOptions,
                    layouts,
                    undefined,
                    makeEvidence(bodyHeight, pictureWidth, pictureHeight),
                );
            expect(canvas(0.7, 0.8, 0.6)).toMatchObject({
                widthPoints: 400 + marginPt,
                heightPoints: 420 + marginPt,
            });
            expect(canvas(0.7, 0.6, 0.82)?.heightPoints).toBeCloseTo(492 + marginPt);
            expect(canvas(0.98, 0.6, 0.82)?.heightPoints).toBeGreaterThan(canvas(0.7, 0.6, 0.82)!.heightPoints);
        });

        it('uses manual content box overrides and falls back cleanly before crops are observed', () => {
            const pages = [
                page({
                    pageNumber: 1,
                    widthPoints: 500,
                    heightPoints: 700,
                }),
                page({
                    pageNumber: 2,
                    widthPoints: 500,
                    heightPoints: 700,
                }),
            ];
            const accumulator = createScanCleanupDocumentCanvasAccumulator();
            addScanCleanupDocumentCanvasPage(accumulator, pages[0]!, croppedOptions, 'single-uncut-page');
            addScanCleanupDocumentCanvasPage(accumulator, pages[1]!, croppedOptions, 'single-uncut-page');
            // Before any crop box has been observed, provisional preview still falls
            // back to the observed leaf geometry so facing halves stay matched during reruns.
            expect(resolveScanCleanupProvisionalDocumentCanvasFromAccumulator(accumulator, 150, croppedOptions, false)).toMatchObject({
                widthPoints: 500,
                heightPoints: 700,
            });

            const withManualCrop: IScanCleanupOptions = {
                ...croppedOptions,
                pageOverrides: {
                    '1': override({
                        manualContentBoxes: {
                            full: {
                                xNormalized: 0.2,
                                yNormalized: 0.1,
                                widthNormalized: 0.5,
                                heightNormalized: 0.6,
                                rotationDegrees: 0,
                            },
                        },
                    }),
                },
            };
            const manualCanvas = resolveScanCleanupDocumentCanvas(pages, 150, withManualCrop, {
                '1': 'single-uncut-page',
                '2': 'single-uncut-page',
            });
            expect(manualCanvas).not.toBeNull();
            expect(manualCanvas!.widthPoints).toBeCloseTo(500 * 0.5 + marginPt, 4);
            expect(manualCanvas!.heightPoints).toBeCloseTo(700 * 0.6 + marginPt, 4);
        });

        it('includes retained left/right offcut crops when sizing a cropped matched canvas', () => {
            const pages = [
                page({
                    pageNumber: 1,
                    widthPoints: 500,
                    heightPoints: 700,
                }),
                page({
                    pageNumber: 2,
                    widthPoints: 600,
                    heightPoints: 700,
                }),
            ];
            const canvas = resolveScanCleanupDocumentCanvas(
                pages,
                150,
                croppedOptions,
                {
                    '1': 'single-uncut-page',
                    '2': 'page-with-offcut',
                },
                undefined,
                {
                    '1': {
                        pageNumber: requirePageNumber(1),
                        layoutClassification: 'single-uncut-page',
                        rotationDegrees: 0,
                        outputs: {
                            full: {
                                contentBox: {
                                    xNormalized: 0.25,
                                    yNormalized: 0.2,
                                    widthNormalized: 0.4,
                                    heightNormalized: 0.5,
                                    rotationDegrees: 0,
                                },
                            },
                        },
                    },
                    '2': {
                        pageNumber: requirePageNumber(2),
                        layoutClassification: 'page-with-offcut',
                        rotationDegrees: 0,
                        automaticSplit: {
                            xNormalized: 0.72,
                            rotationDegrees: 0,
                        },
                        outputs: {
                            left: {
                                contentBox: {
                                    xNormalized: 0.08,
                                    yNormalized: 0.1,
                                    widthNormalized: 0.6,
                                    heightNormalized: 0.8,
                                    rotationDegrees: 0,
                                },
                            },
                        },
                    },
                },
            );
            expect(canvas).not.toBeNull();
            expect(canvas!.widthPoints).toBeCloseTo(600 * 0.6 + marginPt, 4);
            expect(canvas!.heightPoints).toBeCloseTo(700 * 0.8 + marginPt, 4);
        });
    });

    describe('dominant-cohort cropped matching and its size attribution', () => {
        // CPA Vol. 3: 941.76 x 657.6 pt sheets, 5 mm margins on every side.
        const sheet = { widthPoints: 941.76, heightPoints: 657.6 };
        const marginPt = (10 * 72) / 25.4;
        const identity = { ownerId: 'owner', documentRevision: 'revision', matchedSizeSignature: 'signature' };
        const box = (widthNormalized: number, heightNormalized = 0.92) => ({
            contentBox: {
                xNormalized: 0.05,
                yNormalized: 0.04,
                widthNormalized,
                heightNormalized,
                rotationDegrees: 0 as const,
            },
        });
        const spreadEvidence = (pageNumber: number, left: number, right: number): IScanCleanupPagePlanEvidence => ({
            pageNumber: requirePageNumber(pageNumber),
            layoutClassification: 'two-page-spread',
            rotationDegrees: 0,
            outputs: { left: box(left), right: box(right) },
        });
        const singleEvidence = (pageNumber: number, width: number): IScanCleanupPagePlanEvidence => ({
            pageNumber: requirePageNumber(pageNumber),
            layoutClassification: 'single-uncut-page',
            rotationDegrees: 0,
            outputs: { full: box(width) },
        });

        interface IBook {
            pages: IPdfPageSize[];
            layoutByPage: TScanCleanupLayoutByPage;
            evidenceByPage: Record<string, IScanCleanupPagePlanEvidence>;
        }

        /** Spreads with ordinary leaves, except the listed whole sheets and their crop widths. */
        function book(sheets: number, singles: Readonly<Record<number, number>>, widestLeaf = 0.463): IBook {
            const result: IBook = { pages: [], layoutByPage: {}, evidenceByPage: {} };
            for (let pageNumber = 1; pageNumber <= sheets; pageNumber += 1) {
                result.pages.push(page({ pageNumber, ...sheet }));
                const single = singles[pageNumber];
                if (single === undefined) {
                    result.layoutByPage[String(pageNumber)] = 'two-page-spread';
                    const left = pageNumber === 56 ? widestLeaf : 0.37 + (pageNumber % 7) * 0.01;
                    result.evidenceByPage[String(pageNumber)] = spreadEvidence(pageNumber, left, 0.38 + (pageNumber % 5) * 0.01);
                } else {
                    result.layoutByPage[String(pageNumber)] = 'single-uncut-page';
                    result.evidenceByPage[String(pageNumber)] = singleEvidence(pageNumber, single);
                }
            }
            return result;
        }

        function plan(value: IBook, planOptions: IScanCleanupOptions = options) {
            const accumulator = createScanCleanupDocumentCanvasAccumulator();
            for (const pageSize of value.pages) {
                const key = String(pageSize.pageNumber);
                addScanCleanupDocumentCanvasPage(accumulator, pageSize, planOptions, value.layoutByPage[key], value.evidenceByPage[key]);
            }
            return {
                canvas: resolveScanCleanupDocumentCanvas(
                    value.pages,
                    600,
                    planOptions,
                    value.layoutByPage,
                    undefined,
                    value.evidenceByPage,
                ),
                review: resolveScanCleanupMatchedSizeReviewFromAccumulator({
                    accumulator,
                    renderDpi: 600,
                    options: planOptions,
                    layoutEvidenceComplete: true,
                    provisional: false,
                    identity,
                }),
            };
        }

        // The shipped CPA outcome: 67 spreads and five unsplit sheets, four
        // of them carrying both leaves' text across the full sheet width.
        const cpaSingles = { 30: 0.88, 48: 0.877, 50: 0.885, 54: 0.072, 72: 0.915 };

        it('sizes a book from its dominant leaf cohort and fits every wide unresolved sheet onto it', () => {
            const { canvas, review } = plan(book(72, cpaSingles));
            expect(canvas!.widthPoints).toBeCloseTo(0.463 * sheet.widthPoints + marginPt, 4);
            expect(canvas!.heightPoints).toBeCloseTo(0.92 * sheet.heightPoints + marginPt, 4);
            expect(review).toMatchObject({
                identity,
                appliedPolicy: 'cropped-matched',
                settled: true,
                targetWidthPoints: canvas!.widthPoints,
                targetHeightPoints: canvas!.heightPoints,
                totalCount: 4,
            });
            // All four wide sheets are named, not just the widest, and the
            // sparse divider whose crop is ordinary is not.
            expect(review!.entries.map((entry) => [entry.pageNumber, entry.half, entry.axes, entry.role])).toEqual([
                [30, 'whole', 'width', 'fitted-to-canvas'],
                [48, 'whole', 'width', 'fitted-to-canvas'],
                [50, 'whole', 'width', 'fitted-to-canvas'],
                [72, 'whole', 'width', 'fitted-to-canvas'],
            ]);
            expect(review!.entries[3]!.widthPoints).toBeCloseTo(0.915 * sheet.widthPoints + marginPt, 4);
        });

        it('lets an exclusion or a manual crop take a page out of the size decision', () => {
            const excludedAndCropped: IScanCleanupOptions = {
                ...options,
                pageOverrides: {
                    '30': override({ excluded: true }),
                    '72': override({
                        manualContentBoxes: {
                            full: {
                                xNormalized: 0.05,
                                yNormalized: 0.04,
                                widthNormalized: 0.4,
                                heightNormalized: 0.92,
                                rotationDegrees: 0,
                            },
                        },
                    }),
                },
            };
            const { review } = plan(book(72, cpaSingles), excludedAndCropped);
            expect(review!.entries.map((entry) => entry.pageNumber)).toEqual([48, 50]);
            expect(review!.totalCount).toBe(2);
        });

        it('leaves the blank leaves Skip blank pages drops out of the paper vote', () => {
            // Six spreads with one blank leaf each and four whole landscape
            // sheets: 12 of 16 leaves are spread halves, but only 6 of the 10
            // outputs a skipping export produces.
            const landscape = { widthPoints: 400, heightPoints: 300 };
            const value: IBook = { pages: [], layoutByPage: {}, evidenceByPage: {} };
            for (let pageNumber = 1; pageNumber <= 10; pageNumber += 1) {
                value.pages.push(page({ pageNumber, ...landscape }));
                const halfBlank = pageNumber <= 6;
                value.layoutByPage[String(pageNumber)] = halfBlank ? 'two-page-spread' : 'single-uncut-page';
                value.evidenceByPage[String(pageNumber)] = halfBlank
                    ? {
                          pageNumber: requirePageNumber(pageNumber),
                          layoutClassification: 'two-page-spread',
                          rotationDegrees: 0,
                          outputs: { left: box(0.4) },
                      }
                    : singleEvidence(pageNumber, 0.9);
            }
            const kept = plan(value);
            expect(kept.canvas!.widthPoints).toBeCloseTo(0.4 * landscape.widthPoints + marginPt, 4);
            expect(kept.review!.totalCount).toBe(4);
            const skipped = plan(value, { ...options, skipBlankPages: true });
            expect(skipped.canvas!.widthPoints).toBeCloseTo(0.9 * landscape.widthPoints + marginPt, 4);
            expect(skipped.review).toMatchObject({ entries: [], totalCount: 0 });
        });

        it('credits a crop with setting only the axes it reaches the canvas on', () => {
            // A dominant cohort sets the 135 pt height on page 1; a 130 x
            // 125 pt minority crop is admitted and sets only the width.
            const noMargins: IScanCleanupOptions = { ...options, marginsMm: { leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0 } };
            const value: IBook = { pages: [], layoutByPage: {}, evidenceByPage: {} };
            for (let pageNumber = 1; pageNumber <= 20; pageNumber += 1) {
                const minority = pageNumber === 20;
                value.pages.push(page({ pageNumber, widthPoints: minority ? 260 : 200, heightPoints: 300 }));
                value.layoutByPage[String(pageNumber)] = 'single-uncut-page';
                value.evidenceByPage[String(pageNumber)] = {
                    pageNumber: requirePageNumber(pageNumber),
                    layoutClassification: 'single-uncut-page',
                    rotationDegrees: 0,
                    outputs: {
                        full: minority ? box(0.5, 125 / 300) : pageNumber === 1 ? box(0.575, 0.45) : box(0.5, 0.33),
                    },
                };
            }
            const { canvas, review } = plan(value, noMargins);
            expect(canvas!.widthPoints).toBeCloseTo(130, 4);
            expect(canvas!.heightPoints).toBeCloseTo(135, 4);
            expect(review!.entries.map((entry) => [entry.pageNumber, entry.half, entry.axes, entry.role])).toEqual([
                [1, 'whole', 'height', 'sets-size'],
                [20, 'whole', 'width', 'sets-size'],
            ]);
        });

        it('votes a quarter-turned page on the turned paper its crop is measured on', () => {
            const value: IBook = { pages: [], layoutByPage: {}, evidenceByPage: {} };
            for (let pageNumber = 1; pageNumber <= 5; pageNumber += 1) {
                const turned = pageNumber === 5;
                value.pages.push(page({ pageNumber, widthPoints: 300, heightPoints: 500 }));
                value.layoutByPage[String(pageNumber)] = 'single-uncut-page';
                value.evidenceByPage[String(pageNumber)] = {
                    pageNumber: requirePageNumber(pageNumber),
                    layoutClassification: 'single-uncut-page',
                    rotationDegrees: turned ? 90 : 0,
                    outputs: {
                        full: {
                            contentBox: {
                                xNormalized: 0.1,
                                yNormalized: 0.1,
                                widthNormalized: 0.8,
                                heightNormalized: 0.8,
                                rotationDegrees: turned ? 90 : 0,
                            },
                        },
                    },
                };
            }
            const { canvas, review } = plan(value, { ...options, pageOverrides: { '5': override({ rotationDegrees: 90 }) } });
            // Four upright 240 x 400 crops set the size; the turned 400 x 240
            // crop is fitted onto it rather than widening it to 400 pt.
            expect(canvas!.widthPoints).toBeCloseTo(240 + marginPt, 4);
            expect(canvas!.heightPoints).toBeCloseTo(400 + marginPt, 4);
            expect(review!.entries.map((entry) => [entry.pageNumber, entry.axes, entry.role])).toEqual([[5, 'width', 'fitted-to-canvas']]);
        });
    });
});
