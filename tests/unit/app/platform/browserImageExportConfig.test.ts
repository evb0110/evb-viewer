import { browserImageExportConfig } from '@app/platform/browser-api/browserImageExportConfig';
import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import { cast } from '@tests/helpers/cast';
import { describe, expect, it, vi } from 'vitest';

interface ITestPageSpec {
    widthPts: number;
    heightPts: number;
    userUnit?: number;
    sourceDpi?: number | undefined;
    failSourceDpi?: boolean;
    failCleanup?: boolean;
}

function makeEngineDocument(specs: Readonly<Record<number, ITestPageSpec>>) {
    const probedPages: number[] = [];
    const cleanedPages: number[] = [];
    const getOperatorList = vi.fn(() => {
        throw new Error('getOperatorList must not be called');
    });

    const doc = cast<Parameters<typeof browserImageExportConfig>[0]>({
        getPage: async (pageNumber: number) => {
            const spec = specs[pageNumber];
            if (!spec) {
                throw new Error(`Unexpected page ${pageNumber}`);
            }
            return cast({
                pageNumber,
                getViewport: ({ scale, rotation }: { scale: number; rotation?: number }) =>
                    createPdfPageViewport({
                        viewBox: [0, 0, spec.widthPts, spec.heightPts],
                        userUnit: spec.userUnit ?? 1,
                        scale,
                        rotation: rotation ?? 0,
                    }),
                getSourceDpi: async () => {
                    probedPages.push(pageNumber);
                    if (spec.failSourceDpi) {
                        throw new Error(`source DPI probe failed on page ${pageNumber}`);
                    }
                    return spec.sourceDpi;
                },
                getOperatorList,
                cleanup: () => {
                    cleanedPages.push(pageNumber);
                    if (spec.failCleanup) {
                        throw new Error(`cleanup failed on page ${pageNumber}`);
                    }
                },
            });
        },
    });

    return { doc, probedPages, cleanedPages, getOperatorList };
}

describe('browserImageExportConfig', () => {
    it('samples source DPI only on selected probe pages and guards unprobed page dimensions', async () => {
        const specs: Record<number, ITestPageSpec> = {};
        for (let pageNumber = 1; pageNumber <= 10; pageNumber += 1) {
            specs[pageNumber] =
                pageNumber === 8
                    ? { widthPts: 10000, heightPts: 72, sourceDpi: undefined }
                    : { widthPts: 72, heightPts: 108, sourceDpi: pageNumber === 3 ? 1200 : 96 };
        }

        const all = makeEngineDocument(specs);
        // Page 8 is huge (10000 pt) and caps export DPI to 58 even when unprobed.
        // Page 3 (1200 DPI) is outside the 8 evenly spread full-document probes.
        await expect(browserImageExportConfig(all.doc, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10])).resolves.toBe(58);
        expect(all.probedPages).not.toContain(3);
        expect(all.cleanedPages).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        expect(all.getOperatorList).not.toHaveBeenCalled();

        const withoutHugeOrHighDpi = makeEngineDocument(specs);
        await expect(browserImageExportConfig(withoutHugeOrHighDpi.doc, [1, 2, 4, 5, 6, 7, 9, 10])).resolves.toBe(96);

        const singleHighDpi = makeEngineDocument(specs);
        await expect(browserImageExportConfig(singleHighDpi.doc, [3])).resolves.toBe(1200);
        expect(singleHighDpi.probedPages).toEqual([3]);
    });

    it('falls back gracefully when source DPI probing fails or finds no images, and always cleans up', async () => {
        const failing = makeEngineDocument({
            1: { widthPts: 612, heightPts: 792, failSourceDpi: true, failCleanup: true },
            2: { widthPts: 612, heightPts: 792, sourceDpi: 240 },
        });
        await expect(browserImageExportConfig(failing.doc, [1, 2])).resolves.toBe(240);
        expect(failing.cleanedPages).toEqual([1, 2]);

        const noImages = makeEngineDocument({
            1: { widthPts: 612, heightPts: 792, sourceDpi: undefined },
        });
        await expect(browserImageExportConfig(noImages.doc, [1])).resolves.toBe(300);
    });

    it('respects physical UserUnit viewport size and clamps DPI bounds', async () => {
        const scaled = makeEngineDocument({
            1: { widthPts: 200, heightPts: 200, userUnit: 2, sourceDpi: 108 },
        });
        await expect(browserImageExportConfig(scaled.doc, [1])).resolves.toBe(108);

        const ultraLowAndHigh = makeEngineDocument({
            1: { widthPts: 72, heightPts: 72, sourceDpi: 24 },
        });
        await expect(browserImageExportConfig(ultraLowAndHigh.doc, [1])).resolves.toBe(72);

        const ultraHigh = makeEngineDocument({
            1: { widthPts: 72, heightPts: 72, sourceDpi: 2400 },
        });
        await expect(browserImageExportConfig(ultraHigh.doc, [1])).resolves.toBe(1200);
    });
});
