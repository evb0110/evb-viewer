import {describe, expect, it} from 'vitest';
import {OPS} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {resolvePdfRasterDimensions} from '@pdf-core/popplerPageGeometry';
import {createBrowserPdfBoxRaster} from '@app/platform/browser-api/browserPdfRaster';
import {getBrowserOcrRasterSize, readPageSourceDpi} from '@app/platform/browser-api/browserOcrRaster';
import {browserImageExportConfig} from '@app/platform/browser-api/browserImageExportConfig';
import {
    detectPageRasterFromPageSize,
    scaleScanCleanupDpiForPoppler,
    scaleScanCleanupSourceDpiForUserUnit,
    type IPdfPageSize,
} from '@evb/scan-cleanup/core/types';
import {
    resolvePagePreviewDpi,
    resolveScanCleanupAnalysisDpi,
    resolveScanCleanupPageRasterPixels,
    resolveScanCleanupPhysicalPageSize,
    resolveScanCleanupRasterRenderLimits,
    toPhysicalScanCleanupRasterRow,
} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {resolveScanCleanupDocumentCanvas} from '@evb/scan-cleanup/core/policy/documentCanvas';
import {resolveScanCleanupDocumentGuardrail} from '@evb/scan-cleanup/core/policy/effectiveOptions';
import {cast} from '@tests/helpers/cast';

function makePdfjsPageStub(options: {
    mediaWidth: number;
    mediaHeight: number;
    cropX?: number;
    cropY?: number;
    cropWidth?: number;
    cropHeight?: number;
    rotation?: number | undefined;
    userUnit?: number | undefined;
}) {
    const userUnit = options.userUnit ?? 1;
    const rotation = options.rotation ?? 0;
    const cropX = options.cropX ?? 0;
    const cropY = options.cropY ?? 0;
    const cropWidth = options.cropWidth ?? options.mediaWidth;
    const cropHeight = options.cropHeight ?? options.mediaHeight;

    return cast<Parameters<typeof createBrowserPdfBoxRaster>[0]>({
        rotate: rotation,
        view: [cropX, cropY, cropX + cropWidth, cropY + cropHeight],
        getViewport: ({scale, rotation: reqRot}: {scale: number; rotation?: number}) => {
            const effRot = reqRot ?? rotation;
            const effRotated = effRot % 180 !== 0;
            const width = (effRotated ? cropHeight : cropWidth) * userUnit * scale;
            const height = (effRotated ? cropWidth : cropHeight) * userUnit * scale;
            return {
                width,
                height,
                scale,
                rotation: effRot,
                userUnit,
                convertToViewportPoint: (x: number, y: number): [number, number] => {
                    const relX = (x - cropX) * userUnit * scale;
                    const relY = (y - cropY) * userUnit * scale;
                    const w = cropWidth * userUnit * scale;
                    const h = cropHeight * userUnit * scale;
                    if (effRot === 90) {
                        return [h - relY, relX];
                    }
                    if (effRot === 180) {
                        return [w - relX, relY];
                    }
                    if (effRot === 270) {
                        return [relY, w - relX];
                    }
                    return [relX, h - relY];
                },
            };
        },
        getOperatorList: async () => ({fnArray: [], argsArray: []}),
        cleanup: () => undefined,
    });
}

describe('browser vs desktop UserUnit raster & policy parity', () => {
    it('matches desktop physical raster dimensions for createBrowserPdfBoxRaster and getBrowserOcrRasterSize', () => {
        const cases: Array<{pageSize: IPdfPageSize; dpi: number}> = [
            {
                pageSize: {
                    pageNumber: 1,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 200,
                    heightPoints: 200,
                    rotation: 0,
                    userUnit: 2,
                },
                dpi: 144,
            },
            {
                pageSize: {
                    pageNumber: 2,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 200,
                    heightPoints: 300,
                    rotation: 90,
                    userUnit: 2,
                },
                dpi: 150,
            },
            {
                pageSize: {
                    pageNumber: 3,
                    xPoints: 10,
                    yPoints: 20,
                    widthPoints: 180,
                    heightPoints: 240,
                    rotation: 270,
                    userUnit: 2.5,
                },
                dpi: 120,
            },
        ];

        for (const {pageSize, dpi} of cases) {
            const desktopRaster = resolvePdfRasterDimensions(pageSize, dpi);

            const pageStub = makePdfjsPageStub({
                mediaWidth: pageSize.widthPoints + pageSize.xPoints,
                mediaHeight: pageSize.heightPoints + pageSize.yPoints,
                cropX: pageSize.xPoints,
                cropY: pageSize.yPoints,
                cropWidth: pageSize.widthPoints,
                cropHeight: pageSize.heightPoints,
                rotation: pageSize.rotation,
                userUnit: pageSize.userUnit,
            });

            const box = createBrowserPdfBoxRaster(pageStub, pageSize, dpi);
            expect({width: box.width, height: box.height}).toEqual({
                width: desktopRaster.widthPx,
                height: desktopRaster.heightPx,
            });

            const subBox = createBrowserPdfBoxRaster(pageStub, pageSize, dpi, {
                x: 12,
                y: 18,
                width: 64,
                height: 48,
            });
            expect(subBox.x).toBe(box.x + 12);
            expect(subBox.y).toBe(box.y + 18);
            expect(subBox.width).toBe(64);
            expect(subBox.height).toBe(48);

            const ocrSize = getBrowserOcrRasterSize(cast<Parameters<typeof getBrowserOcrRasterSize>[0]>(pageStub), dpi);
            expect(ocrSize).toEqual({
                width: desktopRaster.widthPx,
                height: desktopRaster.heightPx,
            });
        }
    });

    it('divides operator-list image source DPI by UserUnit and keeps browser image export DPI physical', async () => {
        // 600x600 image drawn into a 200x200 user-space box => raw 216 DPI, physical 108 DPI at UserUnit=2.
        const operatorList = {
            fnArray: [OPS.transform, OPS.paintImageXObject],
            argsArray: [
                [200, 0, 0, 200, 0, 0],
                ['img0', 600, 600],
            ],
        };
        expect(readPageSourceDpi(operatorList, 1)).toBe(216);
        expect(readPageSourceDpi(operatorList, 2)).toBe(108);

        const doc = cast<Parameters<typeof browserImageExportConfig>[0]>({
            getPage: async () =>
                cast({
                    getViewport: () => ({width: 400, height: 400, userUnit: 2}),
                    getOperatorList: async () => operatorList,
                    cleanup: () => undefined,
                }),
        });
        const dpi = await browserImageExportConfig(doc, [1]);
        expect(dpi).toBe(108);
    });

    it('keeps scan-cleanup DPI planning, render limits, raster rows, guardrail, and document canvas physical', () => {
        const userUnit2Page: IPdfPageSize = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 200,
            heightPoints: 300,
            rotation: 90,
            userUnit: 2,
        };
        expect(resolveScanCleanupPhysicalPageSize(userUnit2Page)).toEqual({
            widthPoints: 600,
            heightPoints: 400,
            swapsAxes: true,
            userUnit: 2,
        });
        expect(scaleScanCleanupDpiForPoppler(150, 2)).toBe(300);
        expect(scaleScanCleanupSourceDpiForUserUnit(72, 2)).toBe(36);

        const limits = resolveScanCleanupRasterRenderLimits(userUnit2Page, 144);
        expect(limits.expectedWidthPx).toBe(1200);
        expect(limits.expectedHeightPx).toBe(800);
        expect(resolveScanCleanupPageRasterPixels(userUnit2Page, 144, 45_000_000)).toBe(960_000);

        const detected = detectPageRasterFromPageSize({
            ...userUnit2Page,
            dominantImageWidthPx: 400,
            dominantImageHeightPx: 600,
            dominantImageWidthPoints: 200,
            dominantImageHeightPoints: 300,
        });
        expect(detected?.dpi).toBe(72);

        const row = toPhysicalScanCleanupRasterRow(
            1,
            {
                kind: 'image',
                widthPx: 200,
                heightPx: 200,
                bitsPerComponent: 8,
                objectNumber: 10,
                xPpi: 72,
                yPpi: 72,
            },
            2,
        );
        expect(row.xPpi).toBe(36);
        expect(row.yPpi).toBe(36);

        // UserUnit=10 giant page: 612x792 raw => 6120x7920 physical pts (85x110 in).
        const giantUserUnitPage: IPdfPageSize = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 612,
            heightPoints: 792,
            rotation: 0,
            userUnit: 10,
        };
        const analysisDpi = resolveScanCleanupAnalysisDpi(giantUserUnitPage);
        expect(analysisDpi).toBeLessThan(150);
        const analysisLimits = resolveScanCleanupRasterRenderLimits(giantUserUnitPage, analysisDpi);
        expect(analysisLimits.expectedWidthPx * analysisLimits.expectedHeightPx).toBeLessThanOrEqual(45_000_000);

        const previewDpi = resolvePagePreviewDpi(giantUserUnitPage, 150);
        expect(previewDpi).toBeLessThan(150);

        const guardrail = resolveScanCleanupDocumentGuardrail(undefined, undefined, giantUserUnitPage);
        expect(guardrail).toBeDefined();
        expect(guardrail!.width).toBeCloseTo((6120 / 72) * guardrail!.dpi, 5);
        expect(guardrail!.height).toBeCloseTo((7920 / 72) * guardrail!.dpi, 5);

        const canvas = resolveScanCleanupDocumentCanvas([userUnit2Page], 150, {
            preserveOriginalQuality: false,
            layoutMode: 'force-single',
            outputMode: 'bw',
            readingOrder: 'ltr',
            thickness: 0,
            crop: false,
            matchPageSize: true,
            pageAlignment: 'center',
            marginsMm: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
            despeckle: false,
            skipBlankPages: false,
            pageOverrides: {},
        });
        expect(canvas).not.toBeNull();
        expect(canvas!.widthPoints).toBe(600);
        expect(canvas!.heightPoints).toBe(400);
    });
});
