import { describe, expect, it } from 'vitest';
import type { IPdfOptimizeInspection } from '@contracts/electronApiDocuments';
import {
    LOSSLESS_MAX_BYTE_RATIO,
    LOSSY_MAX_BYTE_RATIO,
    PDF_OPTIMIZE_DPI_BOUNDS,
    PDF_OPTIMIZE_PRESET_SETTINGS,
    PDF_OPTIMIZE_QUALITY_BOUNDS,
    PDF_OPTIMIZE_SCALE_BOUNDS,
    recommendPdfOptimizePreset,
    resolveEffectiveRenderDpi,
    resolvePdfOptimizePercent,
    resolvePdfOptimizeSettings,
} from '@pdf-core/pdfOptimization';

describe('resolvePdfOptimizeSettings', () => {
    it('expands each named preset to its settings with the byte ratio, raster pass and qpdf pass they imply', () => {
        expect(resolvePdfOptimizeSettings({ preset: 'lossless' })).toEqual({
            ...PDF_OPTIMIZE_PRESET_SETTINGS.lossless,
            preset: 'lossless',
            maxByteRatio: LOSSLESS_MAX_BYTE_RATIO,
            imageColorMode: 'original',
            pageRaster: null,
            qpdf: {
                compressStreams: true,
                linearize: false,
            },
        });
        expect(resolvePdfOptimizeSettings({ preset: 'balancedScanned' })).toEqual({
            ...PDF_OPTIMIZE_PRESET_SETTINGS.balancedScanned,
            preset: 'balancedScanned',
            maxByteRatio: LOSSY_MAX_BYTE_RATIO,
            imageColorMode: 'original',
            pageRaster: {
                maxDpi: 200,
                encoding: {
                    kind: 'jpeg',
                    quality: 72,
                    grayscale: false,
                },
            },
            qpdf: {
                compressStreams: true,
                linearize: false,
            },
        });
        expect(resolvePdfOptimizeSettings({ preset: 'smallScanned' })).toMatchObject({
            maxDpi: 150,
            jpegQuality: 58,
            imageColorMode: 'grayscale',
            pageRaster: {
                maxDpi: 150,
                encoding: {
                    kind: 'jpeg',
                    quality: 58,
                    grayscale: true,
                },
            },
        });
        // Photos on black-and-white pages stay gray: only scan pages are binarized.
        expect(resolvePdfOptimizeSettings({ preset: 'blackAndWhite' })).toMatchObject({
            maxDpi: 300,
            imageColorMode: 'grayscale',
            pageRaster: {
                maxDpi: 300,
                encoding: { kind: 'black-and-white' },
            },
        });
        expect(resolvePdfOptimizeSettings({ preset: 'highQuality' })).toMatchObject({
            mode: 'lossy',
            maxDpi: 300,
            jpegQuality: 78,
            recompressFlateImages: true,
        });
    });

    it('starts custom from highQuality, or from lossless when its settings ask for lossless', () => {
        expect(resolvePdfOptimizeSettings({ preset: 'custom' })).toEqual({
            ...resolvePdfOptimizeSettings({ preset: 'highQuality' }),
            preset: 'custom',
        });
        expect(
            resolvePdfOptimizeSettings({
                preset: 'custom',
                settings: { mode: 'lossless', stripThumbnails: true },
            }),
        ).toEqual({
            ...resolvePdfOptimizeSettings({ preset: 'lossless' }),
            preset: 'custom',
            stripThumbnails: true,
        });
        expect(
            resolvePdfOptimizeSettings({
                preset: 'custom',
                settings: { maxDpi: 240, jpegQuality: 70, colorMode: 'grayscale', linearize: true },
            }),
        ).toMatchObject({
            mode: 'lossy',
            maxDpi: 240,
            jpegQuality: 70,
            imageColorMode: 'grayscale',
            pageRaster: {
                maxDpi: 240,
                encoding: { kind: 'jpeg', quality: 70, grayscale: true },
            },
            qpdf: { compressStreams: true, linearize: true },
        });
    });

    it('applies overrides on top of a named preset', () => {
        expect(
            resolvePdfOptimizeSettings({ preset: 'balancedScanned', settings: { linearize: true, stripThumbnails: true } }),
        ).toMatchObject({
            preset: 'balancedScanned',
            maxDpi: 200,
            linearize: true,
            stripThumbnails: true,
            qpdf: { compressStreams: true, linearize: true },
        });
    });

    it('holds DPI, quality and imageScale to their bounds, rounding them, and falls back on non-finite values', () => {
        const resolve = (maxDpi: number | null, jpegQuality: number, imageScale?: number) =>
            resolvePdfOptimizeSettings({
                preset: 'custom',
                settings: { maxDpi, jpegQuality, ...(imageScale === undefined ? {} : { imageScale }) },
            });

        expect(resolve(10, 5, 0.1)).toMatchObject({
            maxDpi: PDF_OPTIMIZE_DPI_BOUNDS.min,
            jpegQuality: PDF_OPTIMIZE_QUALITY_BOUNDS.min,
            imageScale: PDF_OPTIMIZE_SCALE_BOUNDS.min,
        });
        expect(resolve(5000, 100, 2)).toMatchObject({
            maxDpi: PDF_OPTIMIZE_DPI_BOUNDS.max,
            jpegQuality: PDF_OPTIMIZE_QUALITY_BOUNDS.max,
            imageScale: PDF_OPTIMIZE_SCALE_BOUNDS.max,
        });
        expect(resolve(199.6, 79.4, 0.75)).toMatchObject({ maxDpi: 200, jpegQuality: 79, imageScale: 0.75 });
        expect(resolve(Number.NaN, Number.POSITIVE_INFINITY, Number.NaN)).toMatchObject({ maxDpi: 300, jpegQuality: 78, imageScale: 1 });
        expect(resolve(null, 80)).toMatchObject({ maxDpi: null, pageRaster: { maxDpi: null } });
        expect(PDF_OPTIMIZE_DPI_BOUNDS).toEqual({ min: 72, max: 600 });
        expect(PDF_OPTIMIZE_QUALITY_BOUNDS).toEqual({ min: 30, max: 95 });
        expect(PDF_OPTIMIZE_SCALE_BOUNDS).toEqual({ min: 0.25, max: 1 });
    });

    it('clears a lossless run of what only a lossy run uses', () => {
        expect(
            resolvePdfOptimizeSettings({
                preset: 'lossless',
                settings: { maxDpi: 150, imageScale: 0.5, colorMode: 'blackAndWhite', recompressFlateImages: true },
            }),
        ).toMatchObject({
            mode: 'lossless',
            maxDpi: null,
            imageScale: 1,
            colorMode: 'original',
            imageColorMode: 'original',
            recompressFlateImages: false,
            maxByteRatio: LOSSLESS_MAX_BYTE_RATIO,
            pageRaster: null,
        });
    });

    it('renders no page when the run is limited to embedded images', () => {
        expect(resolvePdfOptimizeSettings({ preset: 'smallScanned', settings: { scope: 'embeddedImagesOnly' } })).toMatchObject({
            scope: 'embeddedImagesOnly',
            pageRaster: null,
            maxByteRatio: LOSSY_MAX_BYTE_RATIO,
            imageColorMode: 'grayscale',
        });
    });
});

describe('resolveEffectiveRenderDpi', () => {
    it('never renders a page finer than its source', () => {
        expect(resolveEffectiveRenderDpi(300, 150)).toBe(150);
        expect(resolveEffectiveRenderDpi(200, 600)).toBe(200);
        expect(resolveEffectiveRenderDpi(300, 300)).toBe(300);
    });

    it('treats non-finite or non-positive values as unknown', () => {
        expect(resolveEffectiveRenderDpi(200, Number.NaN)).toBe(200);
        expect(resolveEffectiveRenderDpi(200, 0)).toBe(200);
        expect(resolveEffectiveRenderDpi(200, -300)).toBe(200);
        expect(resolveEffectiveRenderDpi(null, Number.POSITIVE_INFINITY)).toBeNull();
        expect(resolveEffectiveRenderDpi(Number.NaN, 150)).toBe(150);
    });

    it('clamps user caps to DPI bounds while preserving measured source DPI without upscaling', () => {
        expect(resolveEffectiveRenderDpi(null, 299.7)).toBe(299);
        expect(resolveEffectiveRenderDpi(300, 149.6)).toBe(149);
        expect(resolveEffectiveRenderDpi(300, 0.4)).toBeNull();
        expect(resolveEffectiveRenderDpi(null, 1200)).toBe(1200);
        expect(resolveEffectiveRenderDpi(null, 60)).toBe(60);
        expect(resolveEffectiveRenderDpi(300, 60)).toBe(60);
        expect(resolveEffectiveRenderDpi(12, null)).toBe(PDF_OPTIMIZE_DPI_BOUNDS.min);
        expect(resolveEffectiveRenderDpi(1200, null)).toBe(PDF_OPTIMIZE_DPI_BOUNDS.max);
        expect(resolveEffectiveRenderDpi(1200, 900)).toBe(PDF_OPTIMIZE_DPI_BOUNDS.max);
    });

    it('applies imageScale on top of source DPI and target cap', () => {
        // A 72-DPI 1-pt-per-pixel scan scales down to 54 or 36 DPI even when cap is 300.
        expect(resolveEffectiveRenderDpi(300, 72, 0.75)).toBe(54);
        expect(resolveEffectiveRenderDpi(300, 72, 0.5)).toBe(36);
        expect(resolveEffectiveRenderDpi(null, 200, 0.5)).toBe(100);
        // When the target cap is already stricter than source * scale, the cap wins.
        expect(resolveEffectiveRenderDpi(150, 400, 0.75)).toBe(150);
    });
});

function inspection(overrides: {
    pageCount?: number;
    bytesBreakdown?: Partial<IPdfOptimizeInspection['bytesBreakdown']>;
    imageSummary?: Partial<IPdfOptimizeInspection['imageSummary']>;
    pageSummary?: Partial<IPdfOptimizeInspection['pageSummary']>;
}): IPdfOptimizeInspection {
    const pageCount = overrides.pageCount ?? 10;
    return {
        fileBytes: 1_000_000,
        pageCount,
        isPartial: false,
        bytesBreakdown: {
            jpegImages: 0,
            flateOrRawImages: 0,
            monochromeImages: 0,
            otherImages: 0,
            fonts: 0,
            contentStreams: 0,
            thumbnails: 0,
            other: 0,
            ...overrides.bytesBreakdown,
        },
        imageSummary: {
            imageCount: 10,
            jpegCount: 0,
            flateOrRawCount: 0,
            monochromeCount: 0,
            minDpi: null,
            maxDpi: null,
            medianDpi: null,
            ...overrides.imageSummary,
        },
        pageSummary: {
            scannedEligiblePages: 0,
            mixedPages: 0,
            vectorOrTextOnlyPages: pageCount,
            ...overrides.pageSummary,
        },
    };
}

describe('recommendPdfOptimizePreset', () => {
    it('suggests lossless for empty documents and documents without images', () => {
        expect(recommendPdfOptimizePreset(inspection({ pageCount: 0 }))).toBe('lossless');
        expect(recommendPdfOptimizePreset(inspection({ imageSummary: { imageCount: 0 }, bytesBreakdown: { fonts: 500 } }))).toBe(
            'lossless',
        );
        expect(recommendPdfOptimizePreset(inspection({ bytesBreakdown: { fonts: 500 } }))).toBe('lossless');
    });

    it('suggests lossless when images are a small share of the bytes', () => {
        expect(recommendPdfOptimizePreset(inspection({ bytesBreakdown: { jpegImages: 300, fonts: 400, contentStreams: 300 } }))).toBe(
            'lossless',
        );
    });

    it('suggests lossless when one-bit images hold most image bytes', () => {
        expect(
            recommendPdfOptimizePreset(
                inspection({
                    bytesBreakdown: { monochromeImages: 600, jpegImages: 400 },
                    pageSummary: { scannedEligiblePages: 10, vectorOrTextOnlyPages: 0 },
                }),
            ),
        ).toBe('lossless');
    });

    it.each([
        ['lossless', 399, 601],
        ['highQuality', 400, 600],
    ])('suggests %s with %i image bytes out of 1,000 near the 40% cutoff', (expected, jpegImages, fonts) => {
        expect(
            recommendPdfOptimizePreset(
                inspection({
                    bytesBreakdown: { jpegImages, fonts },
                    pageSummary: { mixedPages: 10, vectorOrTextOnlyPages: 0 },
                }),
            ),
        ).toBe(expected);
    });

    it.each([
        ['highQuality', 499, 501],
        ['lossless', 500, 500],
    ])('suggests %s with %i monochrome bytes out of 1,000 image bytes near the 50% cutoff', (expected, monochromeImages, jpegImages) => {
        expect(
            recommendPdfOptimizePreset(
                inspection({
                    bytesBreakdown: { monochromeImages, jpegImages },
                    pageSummary: { mixedPages: 10, vectorOrTextOnlyPages: 0 },
                }),
            ),
        ).toBe(expected);
    });

    it('counts a Flate-only image toward the image share of document stream bytes', () => {
        expect(
            recommendPdfOptimizePreset(
                inspection({
                    pageCount: 1,
                    bytesBreakdown: { flateOrRawImages: 600, fonts: 400 },
                    imageSummary: { imageCount: 1, flateOrRawCount: 1 },
                    pageSummary: { mixedPages: 1, vectorOrTextOnlyPages: 0 },
                }),
            ),
        ).toBe('highQuality');
    });

    it('suggests balancedScanned for mostly scanned documents', () => {
        expect(
            recommendPdfOptimizePreset(
                inspection({
                    bytesBreakdown: { jpegImages: 900, other: 100 },
                    pageSummary: { scannedEligiblePages: 5, mixedPages: 2, vectorOrTextOnlyPages: 3 },
                }),
            ),
        ).toBe('balancedScanned');
    });

    it('suggests highQuality for typeset documents whose images hold the bytes', () => {
        expect(
            recommendPdfOptimizePreset(
                inspection({
                    bytesBreakdown: { jpegImages: 600, flateOrRawImages: 200, fonts: 200 },
                    pageSummary: { scannedEligiblePages: 1, mixedPages: 6, vectorOrTextOnlyPages: 3 },
                }),
            ),
        ).toBe('highQuality');
    });

    it('never suggests a preset that changes color', () => {
        for (const scannedEligiblePages of [0, 5, 10]) {
            expect(['smallScanned', 'blackAndWhite']).not.toContain(
                recommendPdfOptimizePreset(
                    inspection({
                        bytesBreakdown: { jpegImages: 1000 },
                        pageSummary: { scannedEligiblePages, vectorOrTextOnlyPages: 10 - scannedEligiblePages },
                    }),
                ),
            );
        }
    });
});

describe('resolvePdfOptimizePercent', () => {
    it.each([
        ['rendering', { total: 4, rendered: 1, assembled: 0 }, 15],
        ['assembling', { total: 4, rendered: 4, assembled: 2 }, 70],
    ] as const)('reports whole-job progress during %s in a four-page optimization', (phase, pages, expected) => {
        expect(resolvePdfOptimizePercent(phase, pages)).toBe(expected);
    });
});
