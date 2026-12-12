import { rm } from 'node:fs/promises';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    clearPdfPageOpsRasterCapabilityCacheForTests,
    detectSourceDpiDetails,
    detectSourceDpiFromPageSizes,
} from '@electron/pdf/sourceDpiDetection';
import { detectSourceDpiDetails as detectCoreSourceDpiDetails } from '@evb/scan-cleanup/core/sourceDpiDetection';
import type { IScanCleanupRunPageOpsOptions } from '@evb/scan-cleanup/core/types';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import { pageOpsPort, type TPageOpsTestDouble } from '@tests/helpers/scanCleanupTestPorts';

const mocks = vi.hoisted(() => ({ runPageOps: vi.fn() }));

vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    probeDesktopPageOpsRasterCapabilities: vi.fn(),
    runDesktopPageOpsWasm: mocks.runPageOps,
}));

const tempDirs: string[] = [];

function makeUse(overrides: {
    kind?: 'image' | 'stencil' | 'mask' | 'smask';
    widthPx: number;
    heightPx: number;
    bitsPerComponent?: number;
    objectNumber?: number;
    xPpi: number;
    yPpi: number;
}) {
    return {
        kind: overrides.kind ?? 'image',
        widthPx: overrides.widthPx,
        heightPx: overrides.heightPx,
        bitsPerComponent: overrides.bitsPerComponent ?? 8,
        objectNumber: overrides.objectNumber ?? 10,
        generationNumber: 0,
        actualObjectNumber: overrides.objectNumber ?? 10,
        actualGenerationNumber: 0,
        imageOrdinal: 0,
        xPpi: overrides.xPpi,
        yPpi: overrides.yPpi,
        filters: ['DCTDecode'],
        encoding: 'jpeg',
        hasJbig2Globals: false,
        hasDecodeParms: false,
        placement: [1, 0, 0, 1, 0, 0],
    };
}

function mockI1SingleResponse(
    pages: Array<{
        pageNumber: number;
        rasterUses: ReturnType<typeof makeUse>[];
        rasterInventoryComplete?: boolean;
        rasterInventoryIncompleteReason?: string;
    }>,
    pageCount = Math.max(1, ...pages.map((page) => page.pageNumber)),
) {
    mocks.runPageOps.mockImplementation(async (_wasmPath: string, request: TDesktopPageOpsRequest) => {
        if (request.kind === 'closeScanCleanupSession') {
            return { closed: true };
        }
        return {
            pageCount,
            pages: pages.map((page) => ({
                pageNumber: page.pageNumber,
                rasterUses: page.rasterUses,
                rasterInventoryComplete: page.rasterInventoryComplete ?? true,
                ...(page.rasterInventoryIncompleteReason === undefined
                    ? {}
                    : { rasterInventoryIncompleteReason: page.rasterInventoryIncompleteReason }),
                hasAnnotations: false,
            })),
        };
    });
}

describe('ocr dpi detection (I1 page-ops Wasm)', () => {
    beforeEach(() => {
        mocks.runPageOps.mockReset();
        clearPdfPageOpsRasterCapabilityCacheForTests();
    });

    afterEach(async () => {
        await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
    });

    it('derives every page raster from verified full-page image metadata without claiming complete compact coverage', async () => {
        const result = detectSourceDpiFromPageSizes([
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 439.6,
                heightPoints: 670,
                rotation: 0,
                dominantImageWidthPx: 2198,
                dominantImageHeightPx: 3350,
                dominantImageWidthPoints: 439.6,
                dominantImageHeightPoints: 670,
            },
            {
                pageNumber: 2,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 424,
                heightPoints: 640.4,
                rotation: 0,
                dominantImageWidthPx: 2120,
                dominantImageHeightPx: 3202,
                dominantImageWidthPoints: 424,
                dominantImageHeightPoints: 640.4,
            },
        ]);

        expect(result?.documentDpi).toBe(360);
        expect(result?.compactLayeredPageCountComplete).toBe(false);
        const [firstRaster, secondRaster] = await Promise.all([result?.getPageRaster(1), result?.getPageRaster(2)]);
        expect(firstRaster).toEqual({
            dpi: 360,
            width: 2198,
            height: 3350,
        });
        expect(secondRaster).toEqual({
            dpi: 360,
            width: 2120,
            height: 3202,
        });
    });

    it('falls back when any page lacks verified full-page raster metadata', () => {
        expect(
            detectSourceDpiFromPageSizes([
                {
                    pageNumber: 1,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0,
                },
            ]),
        ).toBeNull();
    });

    it('uses each page dominant raster instead of a tiny high-DPI object', async () => {
        mockI1SingleResponse(
            [
                { pageNumber: 1, rasterUses: [] },
                { pageNumber: 2, rasterUses: [] },
                { pageNumber: 3, rasterUses: [] },
                {
                    pageNumber: 4,
                    rasterUses: [makeUse({ widthPx: 2630, heightPx: 2159, objectNumber: 3721, xPpi: 72, yPpi: 72 })],
                },
                {
                    pageNumber: 5,
                    rasterUses: [
                        makeUse({ widthPx: 1617, heightPx: 2800, objectNumber: 4330, xPpi: 239, yPpi: 239 }),
                        makeUse({ widthPx: 100, heightPx: 100, objectNumber: 4331, xPpi: 300, yPpi: 300 }),
                    ],
                },
            ],
            5,
        );

        const result = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());

        expect(result.documentDpi).toBe(239);
        expect((await result.getPageRaster(4))?.dpi).toBe(72);
        expect((await result.getPageRaster(5))?.dpi).toBe(239);
        expect(await result.getPageRaster(4)).toEqual({
            dpi: 72,
            width: 2630,
            height: 2159,
        });
        expect(await result.getPageRaster(5)).toEqual({
            dpi: 239,
            width: 1617,
            height: 2800,
        });
        expect(result.compactLayeredPageCountComplete).toBe(true);
    });

    it('keeps a compact layered source background separate from its text-mask grid', async () => {
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [
                        makeUse({
                            kind: 'image',
                            widthPx: 706,
                            heightPx: 1067,
                            bitsPerComponent: 8,
                            objectNumber: 253,
                            xPpi: 120,
                            yPpi: 120,
                        }),
                        makeUse({
                            kind: 'image',
                            widthPx: 2119,
                            heightPx: 3204,
                            bitsPerComponent: 8,
                            objectNumber: 255,
                            xPpi: 360,
                            yPpi: 360,
                        }),
                        makeUse({
                            kind: 'smask',
                            widthPx: 2119,
                            heightPx: 3204,
                            bitsPerComponent: 1,
                            objectNumber: 255,
                            xPpi: 360,
                            yPpi: 360,
                        }),
                    ],
                },
            ],
            1,
        );

        const result = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());

        expect(await result.getPageRaster(1)).toEqual({
            dpi: 360,
            width: 2119,
            height: 3204,
            hasBilevelLayer: true,
            hasDominantBilevelLayer: true,
            backgroundDpi: 120,
        });
        expect(result.compactLayeredPageCount).toBe(1);
        expect(result.compactLayeredPageCountComplete).toBe(true);
    });

    it('reads an inline image occurrence with objectNumber 0', async () => {
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [makeUse({ widthPx: 300, heightPx: 300, objectNumber: 0, xPpi: 150, yPpi: 150 })],
                },
            ],
            1,
        );

        const result = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());

        expect(await result.getPageRaster(1)).toEqual({
            dpi: 150,
            width: 300,
            height: 300,
        });
    });

    it('retains the finer selection-mask grid over a lower-resolution tonal image', async () => {
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [
                        makeUse({
                            kind: 'image',
                            widthPx: 800,
                            heightPx: 1200,
                            bitsPerComponent: 8,
                            objectNumber: 10,
                            xPpi: 100,
                            yPpi: 100,
                        }),
                        makeUse({
                            kind: 'smask',
                            widthPx: 4800,
                            heightPx: 7200,
                            bitsPerComponent: 1,
                            objectNumber: 11,
                            xPpi: 600,
                            yPpi: 600,
                        }),
                    ],
                },
            ],
            1,
        );

        const result = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());

        expect(await result.getPageRaster(1)).toEqual({
            dpi: 600,
            width: 4800,
            height: 7200,
            hasBilevelLayer: true,
            hasDominantBilevelLayer: true,
            backgroundDpi: 100,
        });
    });

    it('recognizes I1 stencil occurrences as dominant bilevel sources', async () => {
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [
                        makeUse({
                            kind: 'image',
                            widthPx: 1200,
                            heightPx: 1800,
                            bitsPerComponent: 8,
                            objectNumber: 10,
                            xPpi: 300,
                            yPpi: 300,
                        }),
                        makeUse({
                            kind: 'stencil',
                            widthPx: 1200,
                            heightPx: 1800,
                            bitsPerComponent: 1,
                            objectNumber: 11,
                            xPpi: 300,
                            yPpi: 300,
                        }),
                    ],
                },
            ],
            1,
        );

        const result = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());

        expect(await result.getPageRaster(1)).toEqual({
            dpi: 300,
            width: 1200,
            height: 1800,
            hasBilevelLayer: true,
            hasDominantBilevelLayer: true,
            backgroundDpi: 300,
        });
    });

    it('probes whole long documents in bounded 256-page I1 windows over one cached session', async () => {
        const seenRanges: string[] = [];
        const sessionIds = new Set<number | undefined>();
        mocks.runPageOps.mockImplementation(async (_wasmPath: string, request: TDesktopPageOpsRequest) => {
            if (request.kind === 'closeScanCleanupSession') {
                return { closed: true };
            }
            if (request.kind !== 'inspectScanCleanupPdf' || request.selector.kind !== 'range') {
                throw new Error(`unexpected PageOps request ${request.kind}`);
            }
            const { first: firstPage, last } = request.selector;
            seenRanges.push(`${String(firstPage)}:${String(last)}`);
            sessionIds.add(request.sessionId);
            const lastPage = Math.min(4096, last);
            return {
                pageCount: 4096,
                pages: Array.from({ length: lastPage - firstPage + 1 }, (_unused, idx) => ({
                    pageNumber: firstPage + idx,
                    rasterInventoryComplete: true,
                    hasAnnotations: false,
                    rasterUses: [makeUse({ widthPx: 1800, heightPx: 2700, objectNumber: 3421, xPpi: 360, yPpi: 360 })],
                })),
            };
        });
        const progress: Array<[number, number]> = [];

        const result = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn(), undefined, undefined, (completed, total) =>
            progress.push([completed, total]),
        );

        expect(seenRanges).toHaveLength(16);
        expect(seenRanges[0]).toBe('1:256');
        expect(seenRanges.at(-1)).toBe('3841:4096');
        expect(sessionIds.size).toBe(1);
        expect(progress.at(-1)).toEqual([4096, 4096]);
        expect(result.documentDpi).toBe(360);
        expect(result.compactLayeredPageCountComplete).toBe(true);
        expect((await result.getPageRaster(1))?.dpi).toBe(360);
        expect((await result.getPageRaster(4096))?.dpi).toBe(360);
    });

    it('never sets compactLayeredPageCountComplete when a late page is incomplete or unexamined', async () => {
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [
                        makeUse({
                            kind: 'image',
                            widthPx: 706,
                            heightPx: 1067,
                            bitsPerComponent: 8,
                            objectNumber: 10,
                            xPpi: 120,
                            yPpi: 120,
                        }),
                        makeUse({
                            kind: 'image',
                            widthPx: 2119,
                            heightPx: 3204,
                            bitsPerComponent: 8,
                            objectNumber: 11,
                            xPpi: 360,
                            yPpi: 360,
                        }),
                        makeUse({
                            kind: 'smask',
                            widthPx: 2119,
                            heightPx: 3204,
                            bitsPerComponent: 1,
                            objectNumber: 11,
                            xPpi: 360,
                            yPpi: 360,
                        }),
                    ],
                },
                {
                    pageNumber: 2,
                    rasterUses: [],
                    rasterInventoryComplete: false,
                    rasterInventoryIncompleteReason: 'extgstate-smask-group',
                },
            ],
            2,
        );

        const incompleteResult = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());
        expect(incompleteResult.compactLayeredPageCountComplete).toBe(false);

        // Unexamined page (pageCount = 3, only pages 1 and 2 returned) must also remain incomplete.
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [makeUse({ widthPx: 1200, heightPx: 1800, xPpi: 300, yPpi: 300 })],
                },
                {
                    pageNumber: 2,
                    rasterUses: [makeUse({ widthPx: 1200, heightPx: 1800, xPpi: 300, yPpi: 300 })],
                },
            ],
            3,
        );
        const missingPageResult = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());
        expect(missingPageResult.compactLayeredPageCountComplete).toBe(false);
    });

    it('propagates failed I1 probes instead of inventing source raster facts', async () => {
        mocks.runPageOps.mockRejectedValueOnce(new Error('evb-pdf-page-ops(inspect-scan-cleanup-pdf) timed out'));
        await expect(detectSourceDpiDetails('/tmp/input.pdf', vi.fn())).rejects.toThrow(
            'evb-pdf-page-ops(inspect-scan-cleanup-pdf) timed out',
        );
    });

    it('preserves K1 unproven termination and skips session close when termination was not proven', async () => {
        const unproven = markUnprovenNativeTermination(
            new Error('evb-pdf-page-ops(inspect-scan-cleanup-pdf) timed out'),
            'page-ops worker exit not proven',
        );
        mocks.runPageOps.mockRejectedValueOnce(unproven);

        const failure = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn(), undefined, [1, 9]).catch((error: unknown) => error);

        expect(getUnprovenNativeTerminationDetail(failure)).toBe('page-ops worker exit not proven');
        expect(mocks.runPageOps).toHaveBeenCalledTimes(1);
    });

    it('passes a 32 MiB response ceiling on I1 probes', async () => {
        const seenOptions: IScanCleanupRunPageOpsOptions[] = [];
        const runPageOps = vi.fn<TPageOpsTestDouble>(async (_wasmPath, request, options) => {
            if (request.kind === 'closeScanCleanupSession') {
                return { closed: true } as never;
            }
            if (options !== undefined) {
                seenOptions.push(options);
            }
            return {
                pageCount: 1,
                pages: [
                    {
                        pageNumber: 1,
                        rasterInventoryComplete: true,
                        hasAnnotations: false,
                        rasterUses: [makeUse({ widthPx: 2400, heightPx: 3600, xPpi: 300, yPpi: 300 })],
                    },
                ],
            } as never;
        });

        const result = await detectCoreSourceDpiDetails(
            '/tmp/book.pdf',
            vi.fn(),
            undefined,
            undefined,
            undefined,
            pageOpsPort(runPageOps),
            {
                pdfPageOpsBinary: '/evb-pdf-page-ops.wasm',
            },
        );

        expect(seenOptions).toHaveLength(1);
        expect(seenOptions[0]?.maxResponseBytes).toBe(32 * 1024 * 1024);
        expect(result.documentDpi).toBe(300);
    });
});
