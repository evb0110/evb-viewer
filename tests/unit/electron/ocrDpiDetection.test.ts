import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {readPdfPageOpsWasmIdentity, resolvePdfPageOpsWasmPath} from '@node-runtime/pdfPageOpsWasmRunner';
import {probeDesktopPageOpsRasterCapabilities} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {
    clearPdfPageOpsRasterCapabilityCacheForTests,
    detectSourceDpi,
    detectSourceDpiDetails,
    detectSourceDpiFromPageSizes,
    verifyPdfPageOpsRasterCapabilities,
} from '@electron/pdf/sourceDpiDetection';
import {detectSourceDpiDetails as detectCoreSourceDpiDetails} from '@evb/scan-cleanup/core/sourceDpiDetection';
import type {IScanCleanupRunCommandOptions} from '@evb/scan-cleanup/core/types';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => ({runOcrCommand: vi.fn()}));

vi.mock('@electron/native-tools/runNativeToolCommand', () => ({runNativeToolCommand: mocks.runOcrCommand}));
vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({probeDesktopPageOpsRasterCapabilities: vi.fn()}));

const tempDirs: string[] = [];

async function makeTempDir() {
    const dir = await mkdtemp(join(tmpdir(), 'evb-dpi-detect-test-'));
    tempDirs.push(dir);
    return dir;
}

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
    mocks.runOcrCommand.mockImplementation(async (_command: string, args: string[]) => {
        if (args.includes('--close-session')) {
            return {stdout: '{"closed":true}', stderr: '', exitCode: 0};
        }
        return {
            stdout: JSON.stringify({
                pageCount,
                pages: pages.map((page) => ({
                    pageNumber: page.pageNumber,
                    rasterUses: page.rasterUses,
                    rasterInventoryComplete: page.rasterInventoryComplete ?? true,
                    ...(page.rasterInventoryIncompleteReason === undefined
                        ? {}
                        : {rasterInventoryIncompleteReason: page.rasterInventoryIncompleteReason}),
                    hasAnnotations: false,
                })),
            }),
            stderr: '',
            exitCode: 0,
        };
    });
}

describe('ocr dpi detection (I1 page-ops Wasm)', () => {
    beforeEach(() => {
        mocks.runOcrCommand.mockReset();
        clearPdfPageOpsRasterCapabilityCacheForTests();
    });

    afterEach(async () => {
        await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, {recursive: true, force: true})));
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
                {pageNumber: 1, rasterUses: []},
                {pageNumber: 2, rasterUses: []},
                {pageNumber: 3, rasterUses: []},
                {
                    pageNumber: 4,
                    rasterUses: [makeUse({widthPx: 2630, heightPx: 2159, objectNumber: 3721, xPpi: 72, yPpi: 72})],
                },
                {
                    pageNumber: 5,
                    rasterUses: [
                        makeUse({widthPx: 1617, heightPx: 2800, objectNumber: 4330, xPpi: 239, yPpi: 239}),
                        makeUse({widthPx: 100, heightPx: 100, objectNumber: 4331, xPpi: 300, yPpi: 300}),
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
                    rasterUses: [makeUse({widthPx: 300, heightPx: 300, objectNumber: 0, xPpi: 150, yPpi: 150})],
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

    it('does not treat an incidental small one-bit image as the dominant source grid', async () => {
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [
                        makeUse({
                            kind: 'image',
                            widthPx: 2400,
                            heightPx: 3600,
                            bitsPerComponent: 8,
                            objectNumber: 10,
                            xPpi: 300,
                            yPpi: 300,
                        }),
                        makeUse({kind: 'mask', widthPx: 200, heightPx: 200, bitsPerComponent: 1, objectNumber: 11, xPpi: 300, yPpi: 300}),
                    ],
                },
            ],
            1,
        );

        const result = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());

        expect(await result.getPageRaster(1)).toEqual({
            dpi: 300,
            width: 2400,
            height: 3600,
            hasBilevelLayer: true,
            backgroundDpi: 300,
        });
    });

    it('retains the finer selection-mask grid over a lower-resolution tonal image', async () => {
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [
                        makeUse({kind: 'image', widthPx: 800, heightPx: 1200, bitsPerComponent: 8, objectNumber: 10, xPpi: 100, yPpi: 100}),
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

    it('keeps the finer continuous grid when a nearly full-page mask is coarser', async () => {
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [
                        makeUse({
                            kind: 'image',
                            widthPx: 3000,
                            heightPx: 4000,
                            bitsPerComponent: 8,
                            objectNumber: 10,
                            xPpi: 600,
                            yPpi: 600,
                        }),
                        makeUse({kind: 'mask', widthPx: 2950, heightPx: 3900, bitsPerComponent: 1, objectNumber: 11, xPpi: 590, yPpi: 590}),
                    ],
                },
            ],
            1,
        );

        const result = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());

        expect(await result.getPageRaster(1)).toEqual({
            dpi: 600,
            width: 3000,
            height: 4000,
            hasBilevelLayer: true,
            hasDominantBilevelLayer: true,
            backgroundDpi: 600,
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

    it('returns the document dpi via detectSourceDpi', async () => {
        mockI1SingleResponse(
            [
                {
                    pageNumber: 1,
                    rasterUses: [makeUse({widthPx: 1262, heightPx: 1036, objectNumber: 3421, xPpi: 200, yPpi: 200})],
                },
            ],
            1,
        );

        await expect(detectSourceDpi('/tmp/input.pdf', vi.fn())).resolves.toBe(200);
    });

    it('probes selected OCR pages in one deduplicated sorted I1 request and never sets compactLayeredPageCountComplete on partial ranges', async () => {
        mockI1SingleResponse(
            [
                {pageNumber: 4, rasterUses: []},
                {pageNumber: 9, rasterUses: []},
            ],
            20,
        );

        const result = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn(), undefined, [9, 4, 4]);

        expect(result.compactLayeredPageCountComplete).toBe(false);
        const inspectCalls = mocks.runOcrCommand.mock.calls.filter(([, args]) => !(args as string[]).includes('--close-session'));
        expect(inspectCalls).toHaveLength(1);
        expect(inspectCalls[0]?.[1]).toEqual(
            expect.arrayContaining(['inspect-scan-cleanup-pdf', '--input', '/tmp/input.pdf', '--pages', '4,9', '--session-id']),
        );
        const closeCalls = mocks.runOcrCommand.mock.calls.filter(([, args]) => (args as string[]).includes('--close-session'));
        expect(closeCalls).toHaveLength(1);
    });

    it('probes whole long documents in bounded 256-page I1 windows over one cached session', async () => {
        const seenRanges: string[] = [];
        const sessionIds = new Set<string>();
        mocks.runOcrCommand.mockImplementation(async (_command: string, args: string[]) => {
            if (args.includes('--close-session')) {
                return {stdout: '{"closed":true}', stderr: '', exitCode: 0};
            }
            const rangeArg = args[args.indexOf('--pages-range') + 1]!;
            seenRanges.push(rangeArg);
            sessionIds.add(args[args.indexOf('--session-id') + 1]!);
            const [firstStr, lastStr] = rangeArg.split(':');
            const firstPage = Number(firstStr);
            const lastPage = Math.min(4096, Number(lastStr));
            return {
                stdout: JSON.stringify({
                    pageCount: 4096,
                    pages: Array.from({length: lastPage - firstPage + 1}, (_unused, idx) => ({
                        pageNumber: firstPage + idx,
                        rasterInventoryComplete: true,
                        hasAnnotations: false,
                        rasterUses: [makeUse({widthPx: 1800, heightPx: 2700, objectNumber: 3421, xPpi: 360, yPpi: 360})],
                    })),
                }),
                stderr: '',
                exitCode: 0,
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
                        makeUse({kind: 'image', widthPx: 706, heightPx: 1067, bitsPerComponent: 8, objectNumber: 10, xPpi: 120, yPpi: 120}),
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
                    rasterUses: [makeUse({widthPx: 1200, heightPx: 1800, xPpi: 300, yPpi: 300})],
                },
                {
                    pageNumber: 2,
                    rasterUses: [makeUse({widthPx: 1200, heightPx: 1800, xPpi: 300, yPpi: 300})],
                },
            ],
            3,
        );
        const missingPageResult = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn());
        expect(missingPageResult.compactLayeredPageCountComplete).toBe(false);
    });

    it('propagates failed I1 probes instead of inventing source raster facts', async () => {
        mocks.runOcrCommand.mockRejectedValueOnce(new Error('evb-pdf-page-ops(inspect-scan-cleanup-pdf) timed out'));
        await expect(detectSourceDpiDetails('/tmp/input.pdf', vi.fn())).rejects.toThrow(
            'evb-pdf-page-ops(inspect-scan-cleanup-pdf) timed out',
        );
    });

    it('preserves K1 unproven termination and skips session close when termination was not proven', async () => {
        const unproven = markUnprovenNativeTermination(
            new Error('evb-pdf-page-ops(inspect-scan-cleanup-pdf) timed out'),
            'page-ops worker exit not proven',
        );
        mocks.runOcrCommand.mockRejectedValueOnce(unproven);

        const failure = await detectSourceDpiDetails('/tmp/input.pdf', vi.fn(), undefined, [1, 9]).catch((error: unknown) => error);

        expect(getUnprovenNativeTerminationDetail(failure)).toBe('page-ops worker exit not proven');
        expect(mocks.runOcrCommand).toHaveBeenCalledTimes(1);
    });

    it('passes a 32 MiB stdout ceiling with rejectOnStdoutTruncation on I1 probes', async () => {
        const seenOptions: IScanCleanupRunCommandOptions[] = [];
        const runCommand = vi.fn(async (_command: string, args: string[], options?: IScanCleanupRunCommandOptions) => {
            if (args.includes('--close-session')) {
                return {stdout: '{"closed":true}', stderr: '', exitCode: 0};
            }
            if (options !== undefined) {
                seenOptions.push(options);
            }
            return {
                stdout: JSON.stringify({
                    pageCount: 1,
                    pages: [
                        {
                            pageNumber: 1,
                            rasterInventoryComplete: true,
                            hasAnnotations: false,
                            rasterUses: [makeUse({widthPx: 2400, heightPx: 3600, xPpi: 300, yPpi: 300})],
                        },
                    ],
                }),
                stderr: '',
                exitCode: 0,
            };
        });

        const result = await detectCoreSourceDpiDetails('/tmp/book.pdf', vi.fn(), undefined, undefined, undefined, runCommand, {
            pdfPageOpsBinary: '/evb-pdf-page-ops.wasm',
        });

        expect(seenOptions).toHaveLength(1);
        expect(seenOptions[0]?.maxStdoutBytes).toBe(32 * 1024 * 1024);
        expect(seenOptions[0]?.rejectOnStdoutTruncation).toBe(true);
        expect(result.documentDpi).toBe(300);
    });

    it('uses the PageOps worker result and declines unavailable artifacts', async () => {
        const probe = vi.mocked(probeDesktopPageOpsRasterCapabilities);
        probe.mockResolvedValueOnce(true).mockRejectedValueOnce(new WebAssembly.CompileError('invalid Wasm'));
        const wasmPath = resolvePdfPageOpsWasmPath();
        expect(wasmPath).not.toBeNull();
        await expect(verifyPdfPageOpsRasterCapabilities()).resolves.toBe(true);
        expect(probe).toHaveBeenNthCalledWith(1, wasmPath, await readPdfPageOpsWasmIdentity(wasmPath!));
        await expect(verifyPdfPageOpsRasterCapabilities(null)).resolves.toBe(false);

        const dir = await makeTempDir();
        const bogusWasm = join(dir, 'corrupt.wasm');
        await writeFile(bogusWasm, 'not-a-wasm-module');
        await expect(verifyPdfPageOpsRasterCapabilities(bogusWasm)).resolves.toBe(false);
        expect(probe).toHaveBeenNthCalledWith(2, bogusWasm, await readPdfPageOpsWasmIdentity(bogusWasm));
        await expect(verifyPdfPageOpsRasterCapabilities(join(dir, 'missing.wasm'))).resolves.toBe(false);
        expect(probe).toHaveBeenCalledTimes(2);
    });
});
