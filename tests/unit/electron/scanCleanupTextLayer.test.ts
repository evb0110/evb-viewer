import {
    inspectScanCleanupSourceTextOmission,
    buildScanCleanupTextLayerPlan,
    buildScanCleanupTextLayerPlanFromPageSizeMap,
    resolveScanCleanupTextLayerInstruction,
} from '@evb/scan-cleanup/core/sourceTextLayer';
import type { IRenderedCleanupOutputPage } from '@evb/scan-cleanup/core/assembleCompactScanCleanupPages';
import {
    planScanCleanupCombinePage,
    resolveScanCleanupMixedLayerExpectation,
    serializeScanCleanupCombinePage,
} from '@evb/scan-cleanup/core/scanCleanupOutputComposition';
import type { IPdfPageSize } from '@evb/scan-cleanup/core/types';
import { markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import { describe, expect, it, vi } from 'vitest';
import { pageOpsPort, type TPageOpsTestDouble } from '@tests/helpers/scanCleanupTestPorts';

const pageSize: IPdfPageSize = {
    pageNumber: 1,
    xPoints: 0,
    yPoints: 0,
    widthPoints: 200,
    heightPoints: 120,
    rotation: 0,
};

function output(overrides: Partial<IRenderedCleanupOutputPage['metadata']> = {}): IRenderedCleanupOutputPage {
    return {
        sourcePageNumber: 1,
        path: '/cleaned.png',
        dpi: 360,
        resolvedOutputMode: 'bw',
        metadata: {
            outputWidthPx: 1_000,
            outputHeightPx: 600,
            canvasWidthPx: 1_000,
            canvasHeightPx: 600,
            layoutClassification: 'single-uncut-page',
            skewApplied: false,
            inputWidthPx: 1_000,
            inputHeightPx: 600,
            placementOffsetXPx: 0,
            placementOffsetYPx: 0,
            forwardTransform: {
                matrix: [
                    [1, 0, 0],
                    [0, 1, 0],
                    [0, 0, 1],
                ],
            },
            rotationDegrees: 0,
            ...overrides,
        } as IRenderedCleanupOutputPage['metadata'],
    };
}

describe('scan-cleanup source text layer', () => {
    it('places an intrinsic PBM and its OCR at the same PDF origin when fitting the page', () => {
        // A 1000 × 600 bitmap fits into half the canvas at (95, 45) from the top left.
        // At 360 dpi, its bottom left is (19, 51) points from the PDF origin.
        const rendered = {
            ...output({
                intrinsicRasterWidthPx: 1_000,
                intrinsicRasterHeightPx: 600,
                matchedCanvasContentWidthPx: 500,
                matchedCanvasContentHeightPx: 300,
                placementOffsetXPx: 95,
                placementOffsetYPx: 45,
                pdfImagePlacement: { xPoints: 19, yPoints: 51, widthPoints: 100, heightPoints: 60 },
            }),
            bilevelPath: '/cleaned.pbm',
        };

        expect(serializeScanCleanupCombinePage(planScanCleanupCombinePage(rendered, undefined))).toBe(
            'image\t200.000000\t120.000000\t/cleaned.pbm\t19.000000\t51.000000\t100.000000\t60.000000',
        );
        expect(resolveScanCleanupTextLayerInstruction(rendered, 0, pageSize)?.matrix).toEqual([0.5, 0, 0, 0.5, 19, 51]);
    });

    it.each(['stencil', 'soft-alpha'] as const)('fits the %s foreground and continuous layer together with OCR', (kind) => {
        const rendered = {
            ...output({
                intrinsicRasterWidthPx: 1000,
                intrinsicRasterHeightPx: 600,
                canvasWidthPx: 800,
                canvasHeightPx: 480,
                matchedCanvasTargetWidthPoints: 160,
                matchedCanvasTargetHeightPoints: 96,
                matchedCanvasContentWidthPx: 500,
                matchedCanvasContentHeightPx: 300,
                placementOffsetXPx: 95,
                placementOffsetYPx: 45,
                pdfImagePlacement: { xPoints: 19, yPoints: 27, widthPoints: 100, heightPoints: 60 },
                layeredForegroundKind: kind,
                layeredBackgroundDpi: 180,
                ...(kind === 'soft-alpha' ? { layeredForegroundDpi: 270 } : {}),
            }),
            backgroundPath: '/plate.ppm',
            ...(kind === 'stencil' ? { foregroundMaskPath: '/ink.pbm' } : { foregroundAlphaPath: '/ink.pgm' }),
        };
        expect(resolveScanCleanupMixedLayerExpectation(rendered.metadata, rendered.dpi, 1)).toEqual({
            foreground: kind === 'stencil' ? { width: 1000, height: 600 } : { width: 750, height: 450 },
            background: { width: 500, height: 300 },
        });
        const record = serializeScanCleanupCombinePage(planScanCleanupCombinePage(rendered, undefined)).split('\t');
        expect(record[0]).toBe(kind === 'stencil' ? 'layered-jpeg' : 'soft-layered-jpeg');
        expect(record.slice(6).map(Number)).toEqual([19, 27, 100, 60]);
        expect(resolveScanCleanupTextLayerInstruction(rendered, 0, pageSize)?.matrix).toEqual([0.5, 0, 0, 0.5, 19, 27]);
    });

    it('bounds a full-sheet background separately from the intrinsic image placed on the sheet', () => {
        const rendered = output({
            canvasWidthPx: 800,
            canvasHeightPx: 480,
            matchedCanvasTargetWidthPoints: 400,
            matchedCanvasTargetHeightPoints: 240,
            layeredForegroundKind: 'stencil',
            layeredBackgroundDpi: 200,
        });
        // A clipped scan materializes the sheet. Its background must fit
        // within the same 144 DPI budget as the foreground.
        expect(resolveScanCleanupMixedLayerExpectation(rendered.metadata, rendered.dpi, 1)).toEqual({
            foreground: { width: 800, height: 480 },
            background: { width: 800, height: 480 },
        });
        const placed = {
            ...rendered.metadata,
            pdfImagePlacement: { xPoints: 100, yPoints: 60, widthPoints: 200, heightPoints: 120 },
        };
        expect(resolveScanCleanupMixedLayerExpectation(placed, rendered.dpi, 1)).toEqual({
            foreground: { width: 1000, height: 600 },
            background: { width: 556, height: 333 },
        });
    });

    it('keeps split ownership in the source raster before padded placement', () => {
        const instruction = resolveScanCleanupTextLayerInstruction(
            output({
                half: 'right',
                sourceRegion: {
                    xPx: 500,
                    yPx: 0,
                    widthPx: 500,
                    heightPx: 600,
                },
                placementOffsetXPx: 25,
                placementOffsetYPx: 25,
            }),
            1,
            {
                ...pageSize,
                xPoints: 10,
                yPoints: 20,
            },
        );
        expect(instruction).toMatchObject({
            sourceRegion: {
                rect: {
                    x: 500,
                    y: 0,
                    width: 500,
                    height: 600,
                },
                matrix: [expect.closeTo(5, 12), 0, 0, expect.closeTo(-5, 12), -50, 700],
            },
        });
    });

    it('keeps known glyphs on their PDF points when a B&W leaf is enlarged before thresholding', () => {
        // A 360 x 216 pt page scanned at 200 dpi, cropped to 900 x 500 px.
        const scannedPage = { ...pageSize, widthPoints: 360, heightPoints: 216 };
        const crop = { inputWidthPx: 1_000, inputHeightPx: 600, rotationDegrees: 0 as const };
        const atSource = resolveScanCleanupTextLayerInstruction(
            {
                ...output({
                    ...crop,
                    outputWidthPx: 900,
                    outputHeightPx: 500,
                    canvasWidthPx: 900,
                    canvasHeightPx: 500,
                    forwardTransform: {
                        matrix: [
                            [1, 0, -40],
                            [0, 1, -30],
                            [0, 0, 1],
                        ],
                    },
                }),
                dpi: 200,
            },
            0,
            scannedPage,
        );
        // The same leaf thresholded on a 600 dpi grid: three output pixels per source pixel.
        const enlarged = resolveScanCleanupTextLayerInstruction(
            {
                ...output({
                    ...crop,
                    outputWidthPx: 2_700,
                    outputHeightPx: 1_500,
                    intrinsicRasterWidthPx: 2_700,
                    intrinsicRasterHeightPx: 1_500,
                    canvasWidthPx: 2_700,
                    canvasHeightPx: 1_500,
                    forwardTransform: {
                        matrix: [
                            [3, 0, -120],
                            [0, 3, -90],
                            [0, 0, 1],
                        ],
                    },
                }),
                dpi: 600,
            },
            0,
            scannedPage,
        );
        const place = (matrix: readonly number[], x: number, y: number) => [
            matrix[0]! * x + matrix[2]! * y + matrix[4]!,
            matrix[1]! * x + matrix[3]! * y + matrix[5]!,
        ];
        // Glyph origins in source user space, and where the crop puts them.
        for (const [x, y] of [
            [100, 150],
            [14.4, 205.2],
            [334.8, 21.6],
        ] as const) {
            const expected = [x - (40 / 200) * 72, y - (216 - 180 - (30 / 200) * 72)];
            const [sourceX, sourceY] = place(atSource!.matrix, x, y);
            const [enlargedX, enlargedY] = place(enlarged!.matrix, x, y);
            expect(Math.abs(enlargedX! - sourceX!)).toBeLessThan(1e-9);
            expect(Math.abs(enlargedY! - sourceY!)).toBeLessThan(1e-9);
            expect(Math.abs(enlargedX! - expected[0]!)).toBeLessThanOrEqual(0.5);
            expect(Math.abs(enlargedY! - expected[1]!)).toBeLessThanOrEqual(0.5);
        }
    });

    it('keeps source text registered when a white left fold tail is clipped', () => {
        const instruction = resolveScanCleanupTextLayerInstruction(
            output({
                outputWidthPx: 1_000,
                outputHeightPx: 600,
                intrinsicRasterWidthPx: 1_100,
                intrinsicRasterHeightPx: 600,
                canvasWidthPx: 1_000,
                canvasHeightPx: 600,
                matchedCanvasContentWidthPx: 1_100,
                matchedCanvasContentHeightPx: 600,
                matchedCanvasIntrinsicOverflowLeftPx: 80,
                placementOffsetXPx: 0,
            }),
            0,
            pageSize,
        );

        expect(instruction!.matrix).toEqual([1, 0, 0, 1, -16, 0]);
    });

    it('keeps source text vertically registered with glyphs after top headroom is trimmed', () => {
        const instruction = resolveScanCleanupTextLayerInstruction(
            output({
                outputWidthPx: 1_000,
                outputHeightPx: 600,
                intrinsicRasterWidthPx: 1_000,
                intrinsicRasterHeightPx: 600,
                canvasWidthPx: 1_000,
                canvasHeightPx: 600,
                matchedCanvasContentWidthPx: 1_000,
                matchedCanvasContentHeightPx: 600,
                matchedCanvasIntrinsicOverflowTopPx: 80,
                placementOffsetYPx: 0,
            }),
            0,
            pageSize,
        );

        // The raster materializer discards 80 source rows. The same 16-point
        // translation moves selectable text onto the glyphs in the output PDF.
        expect(instruction!.matrix).toEqual([1, 0, 0, 1, 0, 16]);
    });

    it('keeps cropped source text registered when content alignment moves the raster', () => {
        const instruction = resolveScanCleanupTextLayerInstruction(
            output({
                outputWidthPx: 800,
                outputHeightPx: 500,
                canvasWidthPx: 500,
                canvasHeightPx: 300,
                matchedCanvasTargetWidthPoints: 100,
                matchedCanvasTargetHeightPoints: 60,
                matchedCanvasContentWidthPx: 400,
                matchedCanvasContentHeightPx: 250,
                placementOffsetXPx: 70,
                placementOffsetYPx: 35,
                forwardTransform: {
                    matrix: [
                        [1, 0, -100],
                        [0, 1, -50],
                        [0, 0, 1],
                    ],
                },
            }),
            0,
            pageSize,
        );

        expect(instruction!.matrix).toEqual([0.5, 0, 0, 0.5, 4, -2]);
    });

    it('marks split halves for semantic filtering without changing affine singles', () => {
        const left = resolveScanCleanupTextLayerInstruction(
            output({
                half: 'left',
                layoutClassification: 'two-page-spread',
                outputWidthPx: 500,
                canvasWidthPx: 500,
            }),
            0,
            pageSize,
        );
        const right = resolveScanCleanupTextLayerInstruction(
            output({
                half: 'right',
                layoutClassification: 'two-page-spread',
                outputWidthPx: 500,
                canvasWidthPx: 500,
                forwardTransform: {
                    matrix: [
                        [1, 0, -500],
                        [0, 1, 0],
                        [0, 0, 1],
                    ],
                },
            }),
            1,
            pageSize,
        );

        expect(left).toMatchObject({
            matrix: [1, 0, 0, 1, 0, 0],
            filterToOutputPage: true,
        });
        expect(right).toMatchObject({
            matrix: [1, 0, 0, 1, -100, 0],
            filterToOutputPage: true,
        });
        expect(resolveScanCleanupTextLayerInstruction(output(), 2, pageSize)).not.toHaveProperty('filterToOutputPage');
    });

    it('maps PDF page rotation and cleanup rotation through the same affine', () => {
        const cleanupRotated = resolveScanCleanupTextLayerInstruction(
            output({
                inputWidthPx: 1_000,
                inputHeightPx: 600,
                outputWidthPx: 600,
                outputHeightPx: 1_000,
                canvasWidthPx: 600,
                canvasHeightPx: 1_000,
                rotationDegrees: 90,
            }),
            0,
            pageSize,
        );
        const sourceRotated = resolveScanCleanupTextLayerInstruction(
            output({
                inputWidthPx: 600,
                inputHeightPx: 1_000,
                outputWidthPx: 600,
                outputHeightPx: 1_000,
                canvasWidthPx: 600,
                canvasHeightPx: 1_000,
            }),
            0,
            {
                ...pageSize,
                rotation: 90,
            },
        );

        const clockwise = [0, -1, 1, 0, 0, 200];
        expect(cleanupRotated!.matrix).toEqual(clockwise);
        expect(sourceRotated!.matrix).toEqual(clockwise);
    });

    it('reports non-affine pages and leaves source-preserved OCR alone', () => {
        const dewarped = output({
            forwardTransform: null,
            dewarpMapping: {
                columns: 2,
                rows: 2,
                outputOrigin: {
                    x: 0,
                    y: 0,
                },
                outputWidth: 1_000,
                outputHeight: 600,
                outputToSource: [],
                sourceToOutput: [],
            },
        });
        const preserved = {
            ...output(),
            sourcePageNumber: 2,
            preservedSource: {
                reason: 'auto-color-compact-layered-no-raster-change' as const,
                sourcePageIndex: 1,
                rotationQuarterTurns: 0,
                cropRect: {
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 120,
                },
                contentTransform: {
                    scale: 1,
                    translateX: 0,
                    translateY: 0,
                },
            },
        };

        expect(
            buildScanCleanupTextLayerPlan(
                [dewarped, preserved],
                [
                    pageSize,
                    {
                        ...pageSize,
                        pageNumber: 2,
                    },
                ],
            ),
        ).toEqual({
            // Every output page is a destination target. The dewarped page has no
            // geometry to map; the preserved page is its own source, so identity.
            pages: [
                {
                    sourcePageIndex: 0,
                    outputPageIndex: 0,
                    matrix: [1, 0, 0, 1, 0, 0],
                    linkOnly: true,
                    unmappedGeometry: true,
                },
                {
                    sourcePageIndex: 1,
                    outputPageIndex: 1,
                    matrix: [1, 0, 0, 1, 0, 0],
                    linkOnly: true,
                },
            ],
            skippedNonAffine: [1],
            alreadyPreserved: [2],
        });
    });

    it('maps a link into a preserved page through the transform its content was placed with', () => {
        const preserved = {
            ...output(),
            preservedSource: {
                reason: 'auto-color-compact-layered-no-raster-change' as const,
                sourcePageIndex: 0,
                rotationQuarterTurns: 0,
                cropRect: {
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 120,
                },
                contentTransform: {
                    scale: 0.5,
                    translateX: 10,
                    translateY: 20,
                },
            },
        };

        expect(buildScanCleanupTextLayerPlan([preserved], [pageSize]).pages).toEqual([
            {
                sourcePageIndex: 0,
                outputPageIndex: 0,
                matrix: [0.5, 0, 0, 0.5, 10, 20],
                linkOnly: true,
            },
        ]);
    });

    it('keys materialized geometry by source page when map insertion is reversed', () => {
        const secondPageSize = {
            ...pageSize,
            pageNumber: 2,
            widthPoints: 400,
            heightPoints: 240,
        };
        const outputs = [
            output(),
            {
                ...output(),
                sourcePageNumber: 2,
            },
        ];
        const plan = buildScanCleanupTextLayerPlanFromPageSizeMap(
            outputs,
            new Map([
                [secondPageSize.pageNumber, secondPageSize],
                [pageSize.pageNumber, pageSize],
            ]),
        );

        expect(plan).toEqual(buildScanCleanupTextLayerPlan(outputs, [pageSize, secondPageSize]));
        expect(plan.pages[0]?.matrix).not.toEqual(plan.pages[1]?.matrix);
    });
});

describe('scan-cleanup source text omission evidence', () => {
    const inspect = (
        pages: Array<{
            pageNumber: number;
            hiddenText?: boolean;
            paintedText?: boolean;
            evbOcrLayer?: boolean;
            uncertain?: string;
        }>,
    ) => {
        const runPageOps = vi.fn<TPageOpsTestDouble>(
            async () =>
                ({
                    format: 'evb-pdf-ocr-text-visibility' as const,
                    schemaVersion: 5 as const,
                    pages: pages.map((page) => ({
                        evbOcrLayer: false,
                        paintedText: false,
                        hiddenText: false,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: null,
                        imageCoverage: 0,
                        bitonalImageCoverage: 0,
                        rotation: 0,
                        ...page,
                    })),
                }) as never,
        );
        return inspectScanCleanupSourceTextOmission({
            pdfPath: '/source.pdf',
            pages: pages.map((page) => page.pageNumber),
            pdfPageOpsBinary: '/page-ops',
            signal: new AbortController().signal,
            runPageOps: pageOpsPort(runPageOps),
        }).then((result) => {
            expect(runPageOps).toHaveBeenCalledWith(
                '/page-ops',
                { kind: 'ocrTextVisibility', inputPath: '/source.pdf', pages: pages.map((page) => page.pageNumber) },
                expect.objectContaining({ commandLabel: 'evb-pdf-page-ops(ocr-text-visibility:scan-cleanup)' }),
            );
            return result;
        });
    };

    it('reports observed text on refused source pages without claiming loss on raster or unknown pages', async () => {
        await expect(
            inspect([
                {
                    pageNumber: 1,
                    hiddenText: true,
                },
                { pageNumber: 2 },
                {
                    pageNumber: 3,
                    paintedText: true,
                },
                {
                    pageNumber: 4,
                    evbOcrLayer: true,
                },
                {
                    pageNumber: 5,
                    uncertain: 'unreadable content',
                },
            ]),
        ).resolves.toEqual({
            count: 3,
            pages: [1, 3, 4],
        });
        await expect(inspect([{ pageNumber: 2 }])).resolves.toBeUndefined();
    });

    it.each([
        new Error('source text command failed'),
        markUnprovenNativeTermination(new Error('source text command timed out'), 'process was not proven dead'),
    ])('propagates the same command failure to the existing job owner: %s', async (error) => {
        await expect(
            inspectScanCleanupSourceTextOmission({
                pdfPath: '/source.pdf',
                pages: [1],
                pdfPageOpsBinary: '/page-ops',
                signal: new AbortController().signal,
                runPageOps: pageOpsPort(async () => {
                    throw error;
                }),
            }),
        ).rejects.toBe(error);
    });
});
