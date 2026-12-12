import { describe, expect, it, vi } from 'vitest';
import { resolvePdfRasterDimensions } from '@pdf-core/popplerPageGeometry';
import { createBrowserPdfBoxRaster } from '@app/platform/browser-api/browserPdfRaster';
import { getBrowserOcrRasterSize, readBrowserOcrPageSourceDpi } from '@app/platform/browser-api/browserOcrRaster';
import { browserImageExportConfig } from '@app/platform/browser-api/browserImageExportConfig';
import type { IPdfPageSize } from '@evb/scan-cleanup/core/types';
import { cast } from '@tests/helpers/cast';

function makePdfPageStub(options: {
    mediaWidth: number;
    mediaHeight: number;
    cropX?: number;
    cropY?: number;
    cropWidth?: number;
    cropHeight?: number;
    rotation?: number | undefined;
    userUnit?: number | undefined;
    sourceDpi?: number | undefined;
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
        getViewport: ({ scale, rotation: reqRot }: { scale: number; rotation?: number }) => {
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
        getSourceDpi: async () => options.sourceDpi,
        cleanup: () => undefined,
    });
}

describe('browser vs desktop UserUnit raster & policy parity', () => {
    it('matches desktop physical raster dimensions for createBrowserPdfBoxRaster and getBrowserOcrRasterSize', () => {
        const cases: Array<{ pageSize: IPdfPageSize; dpi: number }> = [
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

        for (const { pageSize, dpi } of cases) {
            const desktopRaster = resolvePdfRasterDimensions(pageSize, dpi);

            const pageStub = makePdfPageStub({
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
            expect({ width: box.width, height: box.height }).toEqual({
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

    it('keeps physical UserUnit-adjusted source DPI across browser OCR and image export without getOperatorList', async () => {
        const getOperatorList = vi.fn(() => {
            throw new Error('getOperatorList must not be called');
        });
        // 600x600 image drawn into a 200x200 user-space box => physical 108 DPI at UserUnit=2.
        const page = cast<Parameters<typeof readBrowserOcrPageSourceDpi>[0]>({
            getViewport: () => ({ width: 400, height: 400, userUnit: 2 }),
            getSourceDpi: vi.fn(async () => 108),
            getOperatorList,
            cleanup: () => undefined,
        });

        await expect(readBrowserOcrPageSourceDpi(page)).resolves.toBe(108);

        const doc = cast<Parameters<typeof browserImageExportConfig>[0]>({
            getPage: async () => page,
        });
        await expect(browserImageExportConfig(doc, [1])).resolves.toBe(108);
        expect(getOperatorList).not.toHaveBeenCalled();
    });
});
