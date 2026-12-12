import { scanCleanupSourceGeometry } from '@tests/helpers/scanCleanupGeometryFixture';
import { mkdir, mkdtemp, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { existsSync, realpathSync } from 'node:fs';
import type * as nodeFs from 'fs';
import type {
    INativeScanCleanupOutputV3,
    IScanCleanupNormalizedZonePolygon,
    IScanCleanupOptions,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    buildRunnableNativeScanCleanupManifest,
    buildShapeOnlyNativeScanCleanupManifest,
    serializeNativeScanCleanupOptions,
    type IBuildNativeScanCleanupManifestInput,
    type IScanCleanupManifestPageInput,
} from '@evb/scan-cleanup/core/policy/buildRunnableNativeScanCleanupManifest';

import {
    assertScanCleanupPathWithinCanonicalRoot,
    canonicalizeScanCleanupAllowedRoot,
    createScanCleanupPathResolutionCache,
} from '@evb/scan-cleanup/core/assertScanCleanupPathWithinRoot';
import { resolveEffectiveScanCleanupOptions } from '@evb/scan-cleanup/core/policy/effectiveOptions';
import { resolveScanCleanupManifestPageOptions } from '@evb/scan-cleanup/core/policy/scanCleanupManifestPagePolicy';
import { createScanCleanupFacingPairGeometry } from '@evb/scan-cleanup/core/policy/createScanCleanupFacingPairGeometry';
import { ScanCleanupContractError } from '@evb/scan-cleanup/core/errors';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';

const buildGeometryOnlyNativeScanCleanupManifest = (input: IBuildNativeScanCleanupManifestInput) =>
    buildShapeOnlyNativeScanCleanupManifest(input);

const { realpathSyncCalls } = vi.hoisted(() => ({ realpathSyncCalls: [] as string[] }));

// The builder resolves paths through `fs`, and a spy cannot be installed on an
// ESM namespace. Recording the real implementation's arguments is what makes
// "the root is canonicalized once per manifest" observable.
vi.mock('fs', async (importOriginal) => {
    const actual = await importOriginal<typeof nodeFs>();
    const realpathSync = (...args: Parameters<typeof actual.realpathSync>) => {
        realpathSyncCalls.push(String(args[0]));
        return actual.realpathSync(...args);
    };
    const nativeRealpathSync = (...args: Parameters<typeof actual.realpathSync.native>) => {
        realpathSyncCalls.push(String(args[0]));
        return actual.realpathSync.native(...args);
    };
    return {
        ...actual,
        realpathSync: Object.assign(realpathSync, actual.realpathSync, { native: nativeRealpathSync }),
    };
});

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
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
    readingOrder: 'ltr',
    skipBlankPages: false,
    pageOverrides: {},
};

describe('native scan-cleanup manifest builder', () => {
    it("declares a page as wide as two of its document's pages a facing pair to the engine", () => {
        const single = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 464.882,
            heightPoints: 680.315,
            rotation: 0,
        };
        const spread = {
            ...single,
            pageNumber: 2,
            widthPoints: 929.764,
        };
        const landscape = {
            ...single,
            pageNumber: 3,
            widthPoints: 680.315,
            heightPoints: 464.882,
        };
        const turnedSpread = {
            ...spread,
            pageNumber: 4,
            widthPoints: 680.315,
            heightPoints: 929.764,
            rotation: 90,
        };
        const geometry = createScanCleanupFacingPairGeometry();
        for (const page of [single, spread, landscape, turnedSpread]) {
            geometry.add(page);
        }
        const pageOptions = (page: typeof single) =>
            resolveScanCleanupManifestPageOptions({
                options,
                analysisPurpose: 'page-plan',
                qualityPath: 'raster',
                page: {
                    pageNumber: page.pageNumber,
                    dpi: 150,
                    facingPairGeometry: geometry.isFacingPair(page),
                },
            });
        expect(pageOptions(spread).facingPairGeometry).toBe(true);
        expect(pageOptions(turnedSpread).facingPairGeometry).toBe(true);
        expect(pageOptions(single).facingPairGeometry).toBeUndefined();
        expect(pageOptions(landscape).facingPairGeometry).toBeUndefined();
    });

    it('keeps manual crops, exclusion and output mode out of automatic page-plan evidence but retains them for rendering', () => {
        const manualContentBoxes = {
            right: {
                xNormalized: 0.55,
                yNormalized: 0.1,
                widthNormalized: 0.35,
                heightNormalized: 0.8,
                rotationDegrees: 0 as const,
            },
        };
        const optionsWithManualCrop: IScanCleanupOptions = {
            ...options,
            pageOverrides: {
                '1': {
                    rotationDegrees: 0,
                    layoutOverride: 'auto',
                    excluded: true,
                    manualSplit: null,
                    manualContentBoxes,
                    outputModeOverride: 'grayscale',
                },
            },
        };
        const page = {
            inputPath: '/fixtures/input/page-1.png',
            pageNumber: 1,
            dpi: 150,
            pageMetadataPath: '/fixtures/output/page-1.json',
        };
        const pagePlan = buildGeometryOnlyNativeScanCleanupManifest({
            operation: 'analyze',
            analysisPurpose: 'page-plan',
            renderMode: 'preview',
            canvasScope: 'page',
            qualityPath: 'raster',
            options: optionsWithManualCrop,
            pages: [page],
        });
        const preview = buildGeometryOnlyNativeScanCleanupManifest({
            operation: 'render',
            renderMode: 'preview',
            canvasScope: 'page',
            qualityPath: 'raster',
            options: optionsWithManualCrop,
            pages: [
                {
                    ...page,
                    outputs: [
                        {
                            outputPath: '/fixtures/output/page-1.png',
                            metadataPath: '/fixtures/output/page-1-output.json',
                        },
                    ],
                },
            ],
        });

        expect(pagePlan.pages[0]?.options.manualContentBoxes).toEqual({});
        expect(pagePlan.pages[0]?.options.excluded).toBe(false);
        expect(pagePlan.pages[0]?.options.outputMode).toBe('auto');
        expect(preview.pages[0]?.options.manualContentBoxes).toEqual(manualContentBoxes);
        expect(preview.pages[0]?.options.excluded).toBe(true);
        expect(preview.pages[0]?.options.outputMode).toBe('grayscale');
        // The browser engine resolves the same options without a manifest.
        expect(
            resolveScanCleanupManifestPageOptions({
                options: optionsWithManualCrop,
                analysisPurpose: 'page-plan',
                qualityPath: 'raster',
                page,
            }),
        ).toEqual(pagePlan.pages[0]?.options);
        expect(
            resolveScanCleanupManifestPageOptions({
                options: optionsWithManualCrop,
                qualityPath: 'raster',
                page,
            }),
        ).toEqual(preview.pages[0]?.options);
    });

    it('replays sealed source geometry only in the render manifest', () => {
        const sourceCleanupGeometry = scanCleanupSourceGeometry({
            leafBoundaries: { leftEndXNormalized: 0.485, rightStartXNormalized: 0.505, certification: 'kept' },
        });
        const placementAnchors = {
            left: {
                yNormalized: 0.02,
                x: {
                    source: { xNormalized: 0.12, yNormalized: 0.3 },
                    targetOffsetPoints: -85,
                    landmark: 'body-left' as const,
                },
            },
        };
        const automaticSplit = { xNormalized: 0.5, rotationDegrees: 0 as const };
        const documentPrior = {
            dominantLayout: 'two-page-spread' as const,
            cutterRatioMedian: 0.5,
            clusterDims: { widthPx: 1_600, heightPx: 1_250 },
            agreementStrength: 0.8,
            strokeWidthMedianPx: 2.5,
            xHeightMedianPx: 13,
            cutterCorridor: { lowRatio: 0.49, highRatio: 0.52, expectedRatio: 0.5, anchorCount: 3, consideredCount: 4 },
        };
        const page: IScanCleanupManifestPageInput = {
            pageNumber: 1,
            dpi: 150,
            inputPath: '/fixtures/input/page-1.png',
            pageMetadataPath: '/fixtures/output/page-1.json',
            observedLayout: 'two-page-spread',
            sourceCleanupGeometry,
            placementAnchors,
            automaticSplit,
            documentPrior,
        };
        const input = {
            renderMode: 'preview',
            canvasScope: 'document',
            qualityPath: 'raster',
            options: { ...options, pageAlignment: 'ink' },
        } as const;
        const pagePlan = buildGeometryOnlyNativeScanCleanupManifest({
            ...input,
            operation: 'analyze',
            analysisPurpose: 'page-plan',
            pages: [page],
        });
        const render = buildGeometryOnlyNativeScanCleanupManifest({
            ...input,
            operation: 'render',
            pages: [
                {
                    ...page,
                    outputs: [{ outputPath: '/fixtures/output/page-1.png', metadataPath: '/fixtures/output/page-1-output.json' }],
                },
            ],
        });

        expect(pagePlan.pages[0]?.options).not.toHaveProperty('sourceCleanupGeometry');
        expect(render.pages[0]?.options.sourceCleanupGeometry).toStrictEqual(sourceCleanupGeometry);
        expect(render.pages[0]?.options).toMatchObject({ placementAnchors, automaticSplit });
        expect(render.pages[0]?.documentPrior).toStrictEqual(documentPrior);
    });

    it('derives native layout and output mode from reusable detection evidence', () => {
        const manifest = buildGeometryOnlyNativeScanCleanupManifest({
            operation: 'render',
            renderMode: 'preview',
            canvasScope: 'page',
            qualityPath: 'raster',
            options,
            pages: [
                {
                    inputPath: '/fixtures/input/page-1.png',
                    pageNumber: 1,
                    dpi: 150,
                    observedLayout: 'single-uncut-page',
                    resolvedOutputMode: 'bw',
                    pageMetadataPath: '/fixtures/output/page-1.json',
                },
            ],
        });

        expect(manifest.pages[0]?.options).toMatchObject({
            layout: 'force-single',
            outputMode: 'bw',
        });
    });

    it('clamps trusted native pixel limits to the engine guardrails', () => {
        const manifest = buildGeometryOnlyNativeScanCleanupManifest({
            operation: 'render',
            renderMode: 'final',
            canvasScope: 'document',
            qualityPath: 'raster',
            options,
            pages: [
                {
                    inputPath: '/fixtures/input/page-1.png',
                    pageNumber: 1,
                    dpi: 300,
                    pageMetadataPath: '/fixtures/output/page-1.json',
                    resolvedOptions: {
                        maxPixels: Number.MAX_SAFE_INTEGER,
                        maxDimensionPx: Number.MAX_SAFE_INTEGER,
                    },
                },
            ],
        });

        expect(manifest.pages[0]?.options).toMatchObject({
            maxPixels: 160_000_000,
            maxDimensionPx: 40_000,
        });
        expect(() =>
            buildGeometryOnlyNativeScanCleanupManifest({
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'document',
                qualityPath: 'raster',
                options,
                pages: [
                    {
                        inputPath: '/fixtures/input/page-1.png',
                        pageNumber: 1,
                        dpi: 300,
                        pageMetadataPath: '/fixtures/output/page-1.json',
                        resolvedOptions: { maxPixels: Number.NaN },
                    },
                ],
            }),
        ).toThrow(ScanCleanupContractError);
    });

    it.each([
        { label: 'oversized replay', maxPixels: 160_000_000, maxDimensionPx: 99_999 },
        { label: 'at both limits', maxPixels: 80_000_000, maxDimensionPx: 40_000 },
        { label: 'one pixel over the area limit', maxPixels: 80_000_001, maxDimensionPx: 40_000 },
        { label: 'one pixel over the dimension limit', maxPixels: 80_000_000, maxDimensionPx: 40_001 },
    ])('clamps trusted Color render limits ($label)', ({ maxPixels, maxDimensionPx }) => {
        const manifest = buildGeometryOnlyNativeScanCleanupManifest({
            operation: 'render',
            renderMode: 'final',
            canvasScope: 'document',
            qualityPath: 'raster',
            options,
            rasterMaxPixels: 120_000_000,
            pages: [
                {
                    inputPath: '/fixtures/input/page-1.png',
                    pageNumber: 1,
                    dpi: 300,
                    pageMetadataPath: '/fixtures/output/page-1.json',
                    resolvedOptions: { outputMode: 'color', maxPixels, maxDimensionPx },
                },
            ],
        });

        expect(manifest.pages[0]?.options).toMatchObject({
            outputMode: 'color',
            maxPixels: 80_000_000,
            maxDimensionPx: 40_000,
        });
    });

    it('rejects a soft-alpha output plane without a base layer', () => {
        expect(() =>
            buildGeometryOnlyNativeScanCleanupManifest({
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'document',
                qualityPath: 'raster',
                options,
                pages: [
                    {
                        inputPath: '/fixtures/input/page-1.png',
                        pageNumber: 1,
                        dpi: 300,
                        pageMetadataPath: '/fixtures/output/page-1.json',
                        outputs: [
                            {
                                outputPath: '/fixtures/output/page-1.png',
                                metadataPath: '/fixtures/output/page-1-output.json',
                                foregroundAlphaOutputPath: '/fixtures/output/page-1-alpha.pgm',
                            },
                        ],
                    },
                ],
            }),
        ).toThrow(ScanCleanupContractError);
    });

    it.each(['fill', 'picture'] as const)('includes additive option keys for %s-only zones', (kind) => {
        const polygon: IScanCleanupNormalizedZonePolygon = {
            points: [
                {
                    xNormalized: 0.1,
                    yNormalized: 0.1,
                },
                {
                    xNormalized: 0.9,
                    yNormalized: 0.1,
                },
                {
                    xNormalized: 0.9,
                    yNormalized: 0.9,
                },
            ],
            rotationDegrees: 0,
        };
        const manualZones = {
            picture: kind === 'picture' ? [{ polygon, layer: 'painter2' as const }] : [],
            fill: kind === 'fill' ? [polygon] : [],
        };
        const effective = resolveEffectiveScanCleanupOptions({
            options: {
                ...options,
                outputMode: 'mixed',
                pageOverrides: {
                    '1': {
                        rotationDegrees: 0,
                        layoutOverride: 'auto',
                        excluded: false,
                        manualSplit: null,
                        manualZones,
                    },
                },
            },
            pageOverride: {
                rotationDegrees: 0,
                layoutOverride: 'auto',
                excluded: false,
                manualSplit: null,
                manualSkewDegrees: -2.3,
                manualZones,
            },
            dpi: 300,
            qualityPath: 'raster',
            experimental: {
                autoDewarp: true,
                autoDewarpDepth: 1.8,
            },
        });
        const serialized = serializeNativeScanCleanupOptions({
            ...effective,
            despeckleLevel: 'aggressive',
        });

        expect(serialized.despeckleLevel).toBe('aggressive');
        expect(serialized.manualZones).toEqual(manualZones);
        expect(serialized.outputMode).toBe('mixed');
        expect(serialized.manualSkewDegrees).toBe(-2.3);
        expect(serialized.experimental.autoDewarpDepth).toBe(1.8);
    });

    it('bounds the staged Analyze window and only declares a peak alongside it', () => {
        const build = (stagedInputWindow?: number, stagedInputPeakPixels?: number) =>
            buildGeometryOnlyNativeScanCleanupManifest({
                operation: 'analyze',
                analysisPurpose: 'page-plan',
                renderMode: 'preview',
                canvasScope: 'page',
                qualityPath: 'raster',
                options,
                ...(stagedInputWindow === undefined ? {} : { stagedInputWindow }),
                ...(stagedInputPeakPixels === undefined ? {} : { stagedInputPeakPixels }),
                pages: [
                    {
                        inputPath: '/fixtures/input/page-1.png',
                        pageNumber: 1,
                        dpi: 150,
                        pageMetadataPath: '/fixtures/output/page-1.json',
                        outputs: [],
                    },
                ],
            });

        expect(build(4, 2_317_034).stagedInputWindow).toBe(4);
        expect(build(4, 2_317_034).stagedInputPeakPixels).toBe(2_317_034);
        // The sidecar enforces the same ceilings, so the producer can never ask
        // for a residency or a pool larger than the protocol admits. The
        // maxima themselves pass through untouched, and the first value above
        // each one is what the clamp starts answering for.
        expect(build(16, 1_000_000_000).stagedInputWindow).toBe(16);
        expect(build(16, 1_000_000_000).stagedInputPeakPixels).toBe(1_000_000_000);
        expect(build(17, 1_000_000_001).stagedInputWindow).toBe(16);
        expect(build(17, 1_000_000_001).stagedInputPeakPixels).toBe(1_000_000_000);
        expect(build(99, 5_000_000_000).stagedInputWindow).toBe(16);
        expect(build(99, 5_000_000_000).stagedInputPeakPixels).toBe(1_000_000_000);
        // Below the floor a window would promise a residency that cannot serve
        // a single lease, so the smallest window the sidecar can work against
        // is what a zero or negative request becomes.
        expect(build(0).stagedInputWindow).toBe(1);
        expect(build(-4).stagedInputWindow).toBe(1);
        // A window without a peak is the ordinary case for a producer that has
        // not measured its largest page yet; the sidecar falls back to its own
        // pool sizing rather than being denied the lease protocol.
        expect(build(4).stagedInputWindow).toBe(4);
        expect(build(4)).not.toHaveProperty('stagedInputPeakPixels');
        // A declared peak without a window would size a pool for a residency
        // nobody promised to keep.
        expect(build(undefined, 2_317_034)).not.toHaveProperty('stagedInputPeakPixels');
        expect(build()).not.toHaveProperty('stagedInputWindow');
    });
});

describe('runnable native scan-cleanup manifest path containment', () => {
    let temporaryDirectory = '';
    let siblingSentinel = '';
    let root = '';
    let canonicalRoot = '';
    let outside = '';

    const runnable = (pages: Parameters<typeof buildRunnableNativeScanCleanupManifest>[0]['pages'], allowedPathRoot = root) =>
        buildRunnableNativeScanCleanupManifest({
            operation: 'render',
            renderMode: 'final',
            canvasScope: 'document',
            qualityPath: 'raster',
            options,
            allowedPathRoot,
            pages,
        });

    const page = (inputPath: string, outputPath: string) => ({
        inputPath,
        pageNumber: 1,
        dpi: 300,
        pageMetadataPath: join(root, 'page-1.json'),
        outputs: [
            {
                outputPath,
                metadataPath: join(root, 'page-1-output.json'),
            },
        ],
    });

    beforeAll(async () => {
        temporaryDirectory = await mkdtemp(join(tmpdir(), 'scan-cleanup-root-boundary-'));
        // A sibling of the minted directory. Teardown that walks up from a path
        // inside the fixture instead of removing the minted directory itself
        // would take this too, and with it whatever else lives in the OS temp
        // root.
        siblingSentinel = await mkdtemp(join(tmpdir(), 'scan-cleanup-root-boundary-sentinel-'));
        root = join(temporaryDirectory, 'root');
        outside = join(temporaryDirectory, 'outside');
        await mkdir(root);
        await mkdir(outside);
        await mkdir(join(root, 'nested'));
        canonicalRoot = realpathSync(root);
        await writeFile(join(root, 'input.png'), 'input');
        await writeFile(join(outside, 'secret.png'), 'secret');
        await symlink(join(outside, 'secret.png'), join(root, 'input-link.png'));
        await symlink(join(root, 'input.png'), join(root, 'inside-link.png'));
        await symlink(outside, join(root, 'escape-dir'));
        await symlink(join(outside, 'missing.png'), join(root, 'dangling.png'));
    });

    afterAll(async () => {
        if (temporaryDirectory !== '') {
            await rm(temporaryDirectory, {
                recursive: true,
                force: true,
            });
            expect(existsSync(temporaryDirectory)).toBe(false);
        }
        if (siblingSentinel !== '') {
            expect(existsSync(siblingSentinel)).toBe(true);
            await rm(siblingSentinel, {
                recursive: true,
                force: true,
            });
        }
    });

    it('accepts an existing input and a missing output below a real directory', () => {
        expect(() => runnable([page(join(root, 'input.png'), join(root, 'nested/output.png'))])).not.toThrow();
    });

    it('rejects an existing input symlink that points outside the root', () => {
        expect(() => runnable([page(join(root, 'input-link.png'), join(root, 'nested/output.png'))])).toThrow(ScanCleanupContractError);
    });

    it('rejects a missing output below a directory symlinked outside the root', () => {
        expect(() => runnable([page(join(root, 'input.png'), join(root, 'escape-dir/output.png'))])).toThrow(ScanCleanupContractError);
    });

    it('rejects a dangling symlink segment', () => {
        expect(() => runnable([page(join(root, 'dangling.png'), join(root, 'nested/output.png'))])).toThrow(/unresolved symlink/u);
    });

    it('rejects a lexical parent-directory escape', () => {
        expect(() => runnable([page(join(root, 'input.png'), join(root, '../outside/output.png'))])).toThrow(ScanCleanupContractError);
    });

    it('rejects a relative candidate path and a relative root', () => {
        expect(() => runnable([page('input.png', join(root, 'nested/output.png'))])).toThrow(/must be an absolute path/u);
        expect(() => runnable([page(join(root, 'input.png'), join(root, 'nested/output.png'))], 'relative-root')).toThrow(
            /must be an absolute path/u,
        );
    });

    it('rejects a root that does not exist or is not a directory', () => {
        expect(() => runnable([page(join(root, 'input.png'), join(root, 'nested/output.png'))], join(root, 'no-such-root'))).toThrow(
            /allowed root does not exist/u,
        );
        expect(() => runnable([page(join(root, 'input.png'), join(root, 'nested/output.png'))], join(root, 'input.png'))).toThrow(
            /allowed root is not a directory/u,
        );
    });

    it('treats a canonical root alias such as /var and /private/var as the same root', () => {
        // On macOS the OS temp directory is reached through a symlinked /var.
        // The uncanonicalized spelling and its canonical form describe the same
        // directory, and both must accept the same paths.
        expect(() => runnable([page(join(root, 'input.png'), join(root, 'nested/output.png'))], canonicalRoot)).not.toThrow();
        expect(() => runnable([page(join(canonicalRoot, 'input.png'), join(canonicalRoot, 'nested/output.png'))], root)).not.toThrow();
    });

    // Path coverage is proved against what the builder actually emits rather
    // than against a second list of field names kept in this file: every path
    // the manifest carries is located at runtime, and each one is then made to
    // escape on its own.
    const region = {
        xPx: 0,
        yPx: 0,
        widthPx: 16,
        heightPx: 16,
    };
    const detailPlan = (baseMetadataPath: string, baseRasterPath: string, baseCleanedRasterPath: string) => ({
        baseMetadataPath,
        baseRasterPath,
        baseCleanedRasterPath,
        sourceCrop: region,
        fullSourceWidthPx: 32,
        fullSourceHeightPx: 32,
        scale: 1,
        renderRegion: region,
        sampledRegion: region,
    });

    /** Dotted trail of every `*Path` string reachable from `value`. */
    const pathTrails = (value: unknown, trail = ''): string[] => {
        if (Array.isArray(value)) {
            return value.flatMap((entry, index) => pathTrails(entry, `${trail}.${String(index)}`));
        }
        if (value === null || typeof value !== 'object') {
            return [];
        }
        return Object.entries(value).flatMap(([key, entry]) => {
            const fieldTrail = trail === '' ? key : `${trail}.${key}`;
            return key.endsWith('Path') && typeof entry === 'string' ? [fieldTrail] : pathTrails(entry, fieldTrail);
        });
    };

    const setByTrail = (target: unknown, trail: string, value: string) => {
        const segments = trail.split('.');
        let cursor = target as Record<string, unknown>;
        for (const segment of segments.slice(0, -1)) {
            cursor = cursor[segment] as Record<string, unknown>;
        }
        cursor[segments.at(-1)!] = value;
    };

    // Every optional slot filled at once, so the emitted manifest names the
    // complete current path inventory.
    const fullyPopulatedPage = (): IScanCleanupManifestPageInput => ({
        inputPath: join(root, 'input.png'),
        analysisInputPath: join(root, 'input.png'),
        analysisDpi: 150,
        trustedForegroundMaskPath: join(root, 'input.png'),
        trustedMrcBackgroundPath: join(root, 'input.png'),
        pageNumber: 1,
        dpi: 300,
        pageMetadataPath: join(root, 'page-1.json'),
        outputs: [
            {
                outputPath: join(root, 'nested/output.png'),
                metadataPath: join(root, 'page-1-output.json'),
                bilevelOutputPath: join(root, 'nested/output.pbm'),
                backgroundOutputPath: join(root, 'nested/output-background.png'),
                foregroundMaskOutputPath: join(root, 'nested/output-mask.pbm'),
                foregroundAlphaOutputPath: join(root, 'nested/output-alpha.pgm'),
                pictureMaskOutputPath: join(root, 'nested/output-picture-mask.pbm'),
                tonePreservationAlphaOutputPath: join(root, 'nested/output-tone.pgm'),
            },
        ],
        detailRenderPlan: detailPlan(join(root, 'inside-link.png'), join(root, 'inside-link.png'), join(root, 'inside-link.png')),
    });

    it('emits no path the builder input does not already own', () => {
        const page = fullyPopulatedPage();
        const manifest = runnable([page]);

        expect(pathTrails(manifest).toSorted()).toEqual(
            pathTrails(page)
                .map((trail) => `pages.0.${trail}`)
                .toSorted(),
        );
    });

    it.each(pathTrails(fullyPopulatedPage()))('judges %s by the same root as the page input', (trail) => {
        const accepted = fullyPopulatedPage();
        setByTrail(accepted, trail, join(root, 'inside-link.png'));
        expect(() => runnable([accepted])).not.toThrow();

        const escaping = fullyPopulatedPage();
        setByTrail(escaping, trail, join(root, 'input-link.png'));
        expect(() => runnable([escaping])).toThrow(ScanCleanupContractError);
    });

    it('refuses a manifest that carries a path no field descriptor claimed', () => {
        const page = fullyPopulatedPage();
        // A slot the builder does not know about still reaches the wire,
        // because outputs are copied verbatim from caller input. It must not
        // pass unjudged just because no descriptor names it.
        const outputWithFutureSlot: INativeScanCleanupOutputV3 & { futureOutputPath: string } = {
            ...page.outputs![0]!,
            futureOutputPath: join(root, 'nested/future.png'),
        };
        page.outputs = [outputWithFutureSlot];

        expect(() => runnable([page])).toThrow(
            'manifest field pages.0.outputs.0.futureOutputPath was not checked against the allowed root',
        );
        expect(() =>
            buildGeometryOnlyNativeScanCleanupManifest({
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'document',
                qualityPath: 'raster',
                options,
                pages: [page],
            }),
        ).not.toThrow();
    });

    it('refuses an unclaimed path slot that repeats a path checked elsewhere', () => {
        const page = fullyPopulatedPage();
        // The very string a descriptor cleared for `outputPath`. Coverage is
        // owned per emitted field trail, so an unknown slot cannot inherit the
        // verdict a judged slot earned for the same value.
        const outputWithFutureSlot: INativeScanCleanupOutputV3 & { futureOutputPath: string } = {
            ...page.outputs![0]!,
            futureOutputPath: page.outputs![0]!.outputPath,
        };
        page.outputs = [outputWithFutureSlot];

        expect(() => runnable([page])).toThrow(
            'manifest field pages.0.outputs.0.futureOutputPath was not checked against the allowed root',
        );
    });

    it('rejects a root object the canonicalizer never issued', () => {
        expect(() =>
            assertScanCleanupPathWithinCanonicalRoot(
                join(root, 'input.png'),
                {
                    configuredPath: root,
                    canonicalPath: canonicalRoot,
                },
                'forged root path',
            ),
        ).toThrow('forged root path was judged against a root that was never canonicalized');
    });

    it('revalidates a cached descendant before joining a missing path tail', async () => {
        const mutableDirectory = join(root, 'mutable-descendant');
        const allowedRoot = canonicalizeScanCleanupAllowedRoot(root);
        const pathResolutionCache = createScanCleanupPathResolutionCache(allowedRoot);
        await mkdir(mutableDirectory);

        assertScanCleanupPathWithinCanonicalRoot(
            join(mutableDirectory, 'first-output.png'),
            allowedRoot,
            'first output path',
            pathResolutionCache,
        );
        await rm(mutableDirectory, {
            recursive: true,
            force: true,
        });
        await symlink(outside, mutableDirectory);

        expect(() =>
            assertScanCleanupPathWithinCanonicalRoot(
                join(mutableDirectory, 'second-output.png'),
                allowedRoot,
                'second output path',
                pathResolutionCache,
            ),
        ).toThrow('second output path is outside its allowed root');
    });
});
