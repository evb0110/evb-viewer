import { scanCleanupSourceGeometry } from '@tests/helpers/scanCleanupGeometryFixture';
import { describe, expect, it } from 'vitest';
import type { IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { createScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    resolveEffectiveScanCleanupOptions,
    resolveScanCleanupDocumentGuardrail,
    resolveScanCleanupPlannedDpi,
    resolveScanCleanupRequestedRenderDpi,
} from '@evb/scan-cleanup/core/policy/effectiveOptions';

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'bw',
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 1,
        topMm: 2,
        rightMm: 3,
        bottomMm: 4,
    },
    despeckle: true,
    readingOrder: 'ltr',
    skipBlankPages: false,
    pageOverrides: {},
};

describe('effective scan cleanup options', () => {
    it('keeps measured source rasters on their native grid and floors only synthesized binary pages', () => {
        expect(
            resolveScanCleanupRequestedRenderDpi({
                sourceDpi: 200,
                outputCarriesBinaryLayer: true,
                sourceRasterDetected: true,
            }),
        ).toBe(200);
        expect(
            resolveScanCleanupRequestedRenderDpi({
                sourceDpi: 300,
                outputCarriesBinaryLayer: true,
                sourceRasterDetected: true,
            }),
        ).toBe(300);
        expect(
            resolveScanCleanupRequestedRenderDpi({
                sourceDpi: 360,
                outputCarriesBinaryLayer: true,
                sourceRasterDetected: true,
            }),
        ).toBe(360);
        expect(
            resolveScanCleanupRequestedRenderDpi({
                sourceDpi: 200,
                outputCarriesBinaryLayer: true,
                sourceRasterDetected: false,
            }),
        ).toBe(600);
        expect(
            resolveScanCleanupRequestedRenderDpi({
                sourceDpi: 720,
                outputCarriesBinaryLayer: true,
                sourceRasterDetected: false,
            }),
        ).toBe(720);
        expect(
            resolveScanCleanupRequestedRenderDpi({
                sourceDpi: 200,
                outputCarriesBinaryLayer: false,
                sourceRasterDetected: false,
            }),
        ).toBe(200);
    });

    it('budgets uniform renders from physical page geometry, including rotated anisotropic sources', () => {
        const guardrail = resolveScanCleanupDocumentGuardrail(
            {
                width: 9_600,
                height: 4_800,
            },
            600,
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 1_152,
                heightPoints: 1_152,
                rotation: 90,
            },
        );

        expect(guardrail).toEqual({
            dpi: 72,
            width: 1_152,
            height: 1_152,
        });
        expect(
            resolveScanCleanupPlannedDpi({
                sourceDpi: 600,
                outputCarriesBinaryLayer: true,
                sourceRasterDetected: true,
                maxPixels: 60_000_000,
                guardrail,
            }),
        ).toMatchObject({
            requestedRenderDpi: 600,
            dpi: 484,
        });
    });

    it('reuses only non-destructive observed layout labels while preserving explicit page choices', () => {
        expect(
            resolveEffectiveScanCleanupOptions({
                options,
                pageOverride: createScanCleanupPageOverride(),
                dpi: 300,
                observedLayout: 'single-uncut-page',
                qualityPath: 'raster',
            }).layout,
        ).toBe('force-single');
        expect(
            resolveEffectiveScanCleanupOptions({
                options,
                pageOverride: createScanCleanupPageOverride({ layoutOverride: 'spread' }),
                dpi: 300,
                observedLayout: 'single-uncut-page',
                qualityPath: 'raster',
            }).layout,
        ).toBe('force-two-page');
        // Explicit document-level or page-level Force two-page spreads must NOT
        // replay cached automaticSplit / sourceCleanupGeometry from Auto detection,
        // otherwise native cut certification treats the forced layout as an
        // automatic cut and can withdraw it on full-bleed photo spreads.
        const forcedEffective = resolveEffectiveScanCleanupOptions({
            options: { ...options, layoutMode: 'force-two-page' },
            pageOverride: createScanCleanupPageOverride(),
            dpi: 300,
            observedLayout: 'two-page-spread',
            automaticSplit: { xNormalized: 0.485, rotationDegrees: 0 },
            sourceCleanupGeometry: scanCleanupSourceGeometry({
                leafBoundaries: { leftEndXNormalized: 0.48, rightStartXNormalized: 0.49, certification: 'kept' },
            }),
            qualityPath: 'raster',
        });
        expect(forcedEffective.layout).toBe('force-two-page');
        expect(forcedEffective.automaticSplit).toBeUndefined();
        expect(forcedEffective.sourceCleanupGeometry).toBeUndefined();
        expect(
            resolveEffectiveScanCleanupOptions({
                options,
                pageOverride: createScanCleanupPageOverride(),
                dpi: 300,
                observedLayout: 'two-page-spread',
                qualityPath: 'raster',
            }).layout,
        ).toBe('auto');
        expect(
            resolveEffectiveScanCleanupOptions({
                options,
                pageOverride: createScanCleanupPageOverride(),
                dpi: 300,
                observedLayout: 'two-page-spread',
                automaticSplit: {
                    xNormalized: 0.47,
                    rotationDegrees: 0,
                },
                qualityPath: 'raster',
            }),
        ).toMatchObject({
            layout: 'force-two-page',
            automaticSplit: {
                xNormalized: 0.47,
                rotationDegrees: 0,
            },
        });
        expect(
            resolveEffectiveScanCleanupOptions({
                options,
                pageOverride: createScanCleanupPageOverride(),
                dpi: 300,
                observedLayout: 'page-with-offcut',
                qualityPath: 'raster',
            }).layout,
        ).toBe('auto');
        expect(
            resolveEffectiveScanCleanupOptions({
                options,
                pageOverride: createScanCleanupPageOverride(),
                dpi: 300,
                observedLayout: 'page-with-offcut',
                automaticSplit: {
                    xNormalized: 0.08,
                    rotationDegrees: 0,
                },
                qualityPath: 'raster',
            }),
        ).toMatchObject({
            layout: 'page-with-offcut',
            automaticSplit: {
                xNormalized: 0.08,
                rotationDegrees: 0,
            },
        });
    });

    it('replays sealed source geometry only under its cutter, rotation and automatic crop', () => {
        const sourceCleanupGeometry = scanCleanupSourceGeometry({
            leafBoundaries: { leftEndXNormalized: 0.48, rightStartXNormalized: 0.51, certification: 'kept' },
        });
        const automaticSplit = { xNormalized: 0.5, rotationDegrees: 0 as const };
        const input = {
            options,
            pageOverride: createScanCleanupPageOverride(),
            dpi: 300,
            qualityPath: 'raster' as const,
            observedLayout: 'two-page-spread' as const,
            sourceCleanupGeometry,
            automaticSplit,
        };
        expect(resolveEffectiveScanCleanupOptions(input).sourceCleanupGeometry).toEqual(sourceCleanupGeometry);
        expect(
            resolveEffectiveScanCleanupOptions({ ...input, automaticSplit: { ...automaticSplit, xNormalized: 0.52 } })
                .sourceCleanupGeometry,
        ).toBeUndefined();
        expect(
            resolveEffectiveScanCleanupOptions({ ...input, pageOverride: createScanCleanupPageOverride({ rotationDegrees: 90 }) })
                .sourceCleanupGeometry,
        ).toBeUndefined();
        expect(
            resolveEffectiveScanCleanupOptions({
                ...input,
                pageOverride: createScanCleanupPageOverride({
                    manualContentBoxes: {
                        left: { xNormalized: 0.1, yNormalized: 0.1, widthNormalized: 0.35, heightNormalized: 0.8, rotationDegrees: 0 },
                    },
                }),
            }).sourceCleanupGeometry,
        ).toBeUndefined();
    });

    it('passes auto through and gives a concrete page override precedence', () => {
        expect(
            resolveEffectiveScanCleanupOptions({
                options: {
                    ...options,
                    outputMode: 'auto',
                },
                pageOverride: createScanCleanupPageOverride(),
                dpi: 300,
                qualityPath: 'raster',
            }).outputMode,
        ).toBe('auto');

        expect(
            resolveEffectiveScanCleanupOptions({
                options: {
                    ...options,
                    outputMode: 'auto',
                },
                pageOverride: createScanCleanupPageOverride({ outputModeOverride: 'grayscale' }),
                dpi: 300,
                qualityPath: 'raster',
            }).outputMode,
        ).toBe('grayscale');

        // On an Auto two-page spread with no per-page override, keep outputMode 'auto'
        // even when a page-level summary recommendation exists, so facing leaves resolve
        // independently (e.g. grayscale photo facing B&W text).
        expect(
            resolveEffectiveScanCleanupOptions({
                options: {
                    ...options,
                    outputMode: 'auto',
                },
                pageOverride: createScanCleanupPageOverride(),
                observedLayout: 'two-page-spread',
                resolvedOutputMode: 'grayscale',
                dpi: 152,
                qualityPath: 'raster',
            }).outputMode,
        ).toBe('auto');

        // When locked for a single-leaf detail tile on a forced Auto spread,
        // keep the exact resolved leaf outputMode and matching despeckle policy.
        const lockedGrayDetail = resolveEffectiveScanCleanupOptions({
            options: {
                ...options,
                outputMode: 'auto',
                despeckleLevel: 'aggressive',
            },
            pageOverride: createScanCleanupPageOverride({ layoutOverride: 'spread' }),
            resolvedOutputMode: 'grayscale',
            lockResolvedOutputMode: true,
            dpi: 300,
            qualityPath: 'raster',
        });
        expect(lockedGrayDetail.outputMode).toBe('grayscale');
        expect(lockedGrayDetail.despeckle).toBe(false);
        expect(lockedGrayDetail.despeckleLevel).toBe('off');

        const lockedBwDetail = resolveEffectiveScanCleanupOptions({
            options: {
                ...options,
                outputMode: 'auto',
                despeckleLevel: 'aggressive',
            },
            pageOverride: createScanCleanupPageOverride({ layoutOverride: 'spread' }),
            resolvedOutputMode: 'bw',
            lockResolvedOutputMode: true,
            dpi: 300,
            qualityPath: 'raster',
        });
        expect(lockedBwDetail.outputMode).toBe('bw');
        expect(lockedBwDetail.explicitlyRequestedBw).toBeUndefined();
        expect(lockedBwDetail.despeckle).toBe(true);
        expect(lockedBwDetail.despeckleLevel).toBe('aggressive');
    });

    it('carries explicit monochrome provenance without changing Auto leaf modes', () => {
        const effective = (
            outputMode: IScanCleanupOptions['outputMode'],
            override?: 'grayscale' | 'bw',
            resolvedOutputMode: 'bw' | 'grayscale' = 'bw',
        ) =>
            resolveEffectiveScanCleanupOptions({
                options: { ...options, outputMode },
                pageOverride: createScanCleanupPageOverride(override === undefined ? {} : { outputModeOverride: override }),
                resolvedOutputMode,
                dpi: 180,
                qualityPath: 'raster',
            });

        expect(effective('bw').explicitlyRequestedBw).toBe(true);
        expect(effective('auto', 'bw').explicitlyRequestedBw).toBe(true);
        expect(effective('auto')).toMatchObject({ outputMode: 'bw' });
        expect(effective('auto').explicitlyRequestedBw).toBeUndefined();
        expect(effective('bw', 'grayscale', 'grayscale').explicitlyRequestedBw).toBeUndefined();
        expect(effective('auto', undefined, 'grayscale').explicitlyRequestedBw).toBeUndefined();
    });

    it('keeps preserve-original-quality analysis free of raster normalization', () => {
        const effective = resolveEffectiveScanCleanupOptions({
            options,
            pageOverride: createScanCleanupPageOverride(),
            dpi: 300,
            qualityPath: 'lossless',
            experimental: { autoDewarp: true },
        });

        expect(effective.normalizeIllumination).toBe(false);
        expect(effective.binarization).toBe('auto');
        expect(effective.despeckle).toBe(false);
        expect(effective.despeckleLevel).toBe('off');
        expect(effective.experimental.autoDewarp).toBe(false);
        expect(effective.experimental.autoDewarpDepth).toBeUndefined();
    });
});
