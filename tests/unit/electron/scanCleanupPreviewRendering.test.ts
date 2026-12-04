import {describe, it, expect, afterEach, vi} from 'vitest';
import {defaultDependencies, scanCleanupPreviewLifecycle} from '@electron/features/scan-cleanup/scanCleanupPreviewLifecycle';
import {scanCleanupRasterRetention} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import {
    scanCleanupPreviewRenderingOwner,
    type IScanCleanupPreviewRenderingOwner,
} from '@electron/features/scan-cleanup/scanCleanupPreviewRenderingOwner';
import {readFile, readdir, rm, stat, writeFile} from 'fs/promises';
import {dirname, join} from 'path';
import type {IScanCleanupPreviewRequest} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {SCAN_CLEANUP_ERROR_ENVELOPE_SCHEMA} from '@contracts/scan-cleanup/ipc';
import {findSerializableErrorEnvelope} from '@contracts/serializableError';
import {formatScanCleanupErrorByCode} from '@app/modules/scan-cleanup/runtime/formatScanCleanupErrorMessage';
import EN_MESSAGES from '@i18n-app/messages/en';
import type {TTranslateFn} from '@i18n-app';
import {requirePageNumber} from '@contracts/pageNumbers';
import {requireRequestId} from '@contracts/shared';
import {atomicReplace} from '@electron/utils/atomicReplace';
import {createArrayBackedPdfPageSizeStore} from '@evb/scan-cleanup/core/pdfPageSizes';
import {writeScanCleanupDetectionMetadata as writeDetectionMetadata} from '@tests/unit/electron/writeScanCleanupDetectionMetadata';
import {
    BASE_ANALYSIS_CACHE_BYTE_LIMIT,
    previewIdentityKey,
    type IBasePreviewAnalysis,
    type IScanCleanupPreviewDependencies,
} from '@electron/features/scan-cleanup/scanCleanupPreviewShared';
import {pruneBaseAnalysisCache} from '@electron/features/scan-cleanup/scanCleanupPreviewRenderingPipeline';
import {formatScanCleanupWarningEvent} from '@evb/scan-cleanup/core/policy/scanCleanupWarningEvents';
import {
    createScanCleanupPreviewTestContext,
    createScanCleanupPageRasterSource,
    decodePpm,
    detectionRequest,
    DOCUMENT_CANVAS,
    DOCUMENT_PAGE_SIZES,
    documentPrior,
    PNG,
    pngWithDimensions,
    ppmWithDimensions,
    previewOf,
    rasterPixels,
    request,
    SETTLED_SINGLE_LAYOUT_BY_PAGE,
    sender,
    waitForRelease,
} from '@tests/unit/electron/scanCleanupPreviewHarness';
import {isPathWithinRoot} from '@tests/helpers/isPathWithinRoot';
import {cast} from '@tests/helpers/cast';

type TDetailPreviewManifest = Record<
    'pages',
    Array<{
        options: Record<string, unknown>;
        detailRenderPlan?: {
            baseMetadataPath?: string;
            baseCleanedRasterPath?: string;
            sourceCrop: {
                xPx: number;
                yPx: number;
                widthPx: number;
                heightPx: number;
            };
            renderRegion: {
                xPx: number;
                yPx: number;
                widthPx: number;
                heightPx: number;
            };
        };
        outputs: Array<{
            outputPath: string;
            metadataPath: string;
        }>;
    }>
>;

function createRenderingScenarioOwner(deps: IScanCleanupPreviewDependencies): IScanCleanupPreviewRenderingOwner {
    const retention = scanCleanupRasterRetention(deps);
    const owner = scanCleanupPreviewRenderingOwner(deps, retention);
    return {
        cancel: owner.cancel,
        dispose: async () => {
            await owner.dispose();
            await retention.dispose();
        },
        preview: owner.preview,
    };
}

const dirs: string[] = [];
const dependenciesOverride = {resolveRasterAdmissionPolicy: () => ({rasterConcurrency: 2})};

async function previewFixture() {
    const {dir, deps} = await createScanCleanupPreviewTestContext(dirs, dependenciesOverride);
    const service = createRenderingScenarioOwner(deps);
    return {
        dir,
        deps,
        service,
    };
}

async function previewDependencies() {
    return createScanCleanupPreviewTestContext(dirs, dependenciesOverride);
}

afterEach(async () => {
    await Promise.all(
        dirs.splice(0).map((dir) =>
            rm(dir, {
                recursive: true,
                force: true,
            }),
        ),
    );
});

it('tells the reader when the source PDF disappeared before a preview', async () => {
    const {dir, deps} = await createScanCleanupPreviewTestContext(dirs, {
        ...dependenciesOverride,
        getSourceStatIdentity: defaultDependencies.getSourceStatIdentity!,
    });
    const service = createRenderingScenarioOwner(deps);
    try {
        const error = await previewOf(service, sender(), {
            ...request,
            sourcePdfPath: join(dir, 'missing-source.pdf'),
        }).then(
            () => null,
            (cause: unknown) => cause,
        );
        const envelope = findSerializableErrorEnvelope(error, SCAN_CLEANUP_ERROR_ENVELOPE_SCHEMA);
        expect(envelope).not.toBeNull();
        const errors: Record<string, string> = EN_MESSAGES.scanCleanup.errors;
        const t: TTranslateFn = (key, ..._args) => errors[key.replace('scanCleanup.errors.', '')] ?? key;
        const message = formatScanCleanupErrorByCode({t, locale: 'en'}, envelope!.code, envelope!.message);
        expect(message).toMatch(/^The source (?:PDF|file) (?:is missing|is no longer available|could not be found)\b/iu);
    } finally {
        await service.dispose();
    }
});

export async function scenarioReturnsRealSidecarBytesAndValidatedMetadata(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    const runSidecar = deps.runSidecar;
    let previewMatchPageSize: boolean | undefined;
    let previewMode = false;
    let previewDocumentPrior: unknown;
    let previewOptions: Record<string, unknown> | undefined;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            renderMode?: string;
            pages: Array<{
                options: {matchPageSize: boolean} & Record<string, unknown>;
                documentPrior?: unknown;
            }>;
        };
        previewMatchPageSize = manifest.pages[0]?.options.matchPageSize;
        previewOptions = manifest.pages[0]?.options;
        previewMode = manifest.renderMode === 'preview';
        previewDocumentPrior = manifest.pages[0]?.documentPrior;
        await runSidecar(binary, manifestPath, signal, log, onProgress);
    });
    const service = createRenderingScenarioOwner(deps);
    const result = await previewOf(service, sender(), {
        ...request,
        documentPrior,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
        pagePlanEvidence: {
            pageNumber: requirePageNumber(1),
            rotationDegrees: 0,
            layoutClassification: 'single-uncut-page',
            outputs: {
                full: {
                    contentBox: {
                        xNormalized: 0.1,
                        yNormalized: 0.2,
                        widthNormalized: 0.7,
                        heightNormalized: 0.6,
                        rotationDegrees: 0,
                    },
                    detectedSkewDegrees: -0.2,
                },
            },
        },
    });
    expect(deps.runSidecar).toHaveBeenCalledOnce();
    expect(previewMatchPageSize).toBe(true);
    expect(previewMode).toBe(true);
    expect(previewDocumentPrior).toEqual(documentPrior);
    expect(previewOptions).toMatchObject({
        layout: 'force-single',
        automaticContentBoxes: {
            full: {
                xNormalized: 0.1,
                yNormalized: 0.2,
                widthNormalized: 0.7,
                heightNormalized: 0.6,
                rotationDegrees: 0,
            },
        },
        automaticSkewDegrees: {full: -0.2},
    });
    await service.dispose();
    await expect(readdir(dir)).resolves.toHaveLength(0);
    expect(result).toMatchObject({
        pageNumber: 1,
        totalPages: 3,
        rawWidthPx: 1,
        rawHeightPx: 1,
        outputs: [
            {
                metadata: {
                    half: 'full',
                    skewConfidence: 2.4,
                    illuminationNormalized: true,
                    despeckleFallback: true,
                    contentDiagnostics: {
                        sideConfidence: {left: 0.7},
                        textMask: {lineCount: 1},
                        acceptedTrims: [
                            {
                                side: 'top',
                                iteration: 1,
                                removedBlocks: [{pictureMaskOverlapPixels: 0}],
                            },
                        ],
                        protectedBlocks: [
                            {
                                pictureMaskOverlapPixels: 1,
                                headingEvidence: true,
                            },
                        ],
                    },
                    textToneDiagnostics: {
                        applied: true,
                        rule: 'applied',
                        inkAnchor: 133,
                        outsideMidtoneLargestComponentHeightFraction: 0.01,
                    },
                },
            },
        ],
        pageMetadata: {
            skewConfidence: 2.4,
            recommendedOutputModeReason: 'text-with-pictures',
            outputDiagnostics: [
                {
                    half: 'full',
                    contentDiagnostics: {
                        sideConfidence: {left: 0.7},
                        acceptedTrims: [{side: 'top'}],
                        protectedBlocks: [{headingEvidence: true}],
                    },
                    textToneDiagnostics: {
                        rule: 'applied',
                        inkAnchor: 133,
                    },
                },
            ],
        },
    });
}

export async function scenarioDoesNotUpscaleAProven72DPIRasterDocumentForItsBasePreview(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.getPageSizes = vi.fn(async () =>
        DOCUMENT_PAGE_SIZES.map((page) => ({
            ...page,
            dominantImageWidthPx: 612,
            dominantImageHeightPx: 792,
            dominantImageWidthPoints: 612,
            dominantImageHeightPoints: 792,
        })),
    );
    const originalSidecar = deps.runSidecar;
    let manifest: {
        documentCanvas?: {
            widthPx: number;
            heightPx: number;
        };
        pages: Array<{
            options: {
                dpi: number;
                sourceDpi: number;
                requestedRenderDpi: number;
            };
        }>;
    } | null = null;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        manifest = JSON.parse(await readFile(manifestPath, 'utf8'));
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });

    await previewOf(createRenderingScenarioOwner(deps), sender(), {
        ...request,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
    });

    expect(vi.mocked(deps.renderPage).mock.calls[0]?.[5]).toBe(72);
    expect(manifest).toMatchObject({
        documentCanvas: {
            widthPx: 612,
            heightPx: 792,
        },
        pages: [
            {
                options: {
                    dpi: 72,
                    sourceDpi: 72,
                    requestedRenderDpi: 72,
                },
            },
        ],
    });
}

export async function scenarioBoundsAPhysicallyOversizedScanPreviewBeforePopplerRasterizesIt(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.getPageCount = vi.fn(async () => 1);
    deps.getPageSizeStore = vi.fn(async () =>
        createArrayBackedPdfPageSizeStore([
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 4_676,
                heightPoints: 3_328,
                rotation: 0,
                dominantImageWidthPx: 4_676,
                dominantImageHeightPx: 3_328,
                dominantImageWidthPoints: 4_676,
                dominantImageHeightPoints: 3_328,
            },
        ]),
    );
    const originalSidecar = deps.runSidecar;
    let manifest: {
        documentCanvas?: {
            widthPx: number;
            heightPx: number;
        };
        pages: Array<{
            analysisDpi?: number;
            options: {
                dpi: number;
                sourceDpi: number;
                requestedRenderDpi: number;
            };
        }>;
    } | null = null;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        manifest = JSON.parse(await readFile(manifestPath, 'utf8'));
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });

    await previewOf(createRenderingScenarioOwner(deps), sender(), {
        ...request,
        layoutByPage: {'1': 'single-uncut-page'},
    });
    // The raster is what the pixel budget bounds: this sheet is rendered
    // at half the resolution it asks for so Poppler never materializes a
    // 15-megapixel preview.
    expect(vi.mocked(deps.renderPage).mock.calls[0]?.[5]).toBe(36);
    expect((4_676 / 72) * 36 * ((3_328 / 72) * 36)).toBeLessThanOrEqual(4_000_000);
    // The document canvas is not bounded by that raster: it is the page
    // the run will produce, sampled at the document's own resolution, so
    // every placement decision on it lands where the output lands it.
    expect(manifest).toMatchObject({
        documentCanvas: {
            widthPx: 4_676,
            heightPx: 3_328,
        },
        pages: [
            {
                options: {
                    dpi: 72,
                    sourceDpi: 72,
                    requestedRenderDpi: 72,
                },
            },
        ],
    });
    // Routing analysis also runs on the scan's own 72-DPI pixels. A 150-DPI
    // plane of this sheet is 67 megapixels, over the cap preview reads with,
    // so preview used to fail here before showing anything.
    expect(manifest).toMatchObject({pages: [{analysisDpi: 72}]});
    for (const call of vi.mocked(deps.renderPage).mock.calls) {
        expect(call[5]).toBeLessThanOrEqual(72);
    }
}

export async function scenarioStreamsTheDisplayRasterButCleansBinaryPreviewTextOnTheSourceGrid(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.detectRasterPages = vi.fn(async () =>
        createScanCleanupPageRasterSource({
            pages: [1],
            sourceDpiByPage: new Map([[1, 300]]),
        }),
    );
    const renderDpis: number[] = [];
    const renderPpmDpis: number[] = [];
    deps.renderPage = vi.fn(async (_paths, _log, _page, _source, outputPath, dpi) => {
        renderDpis.push(dpi);
        await writeFile(`${outputPath.replace(/\.png$/u, '')}.png`, PNG);
    });
    deps.renderPagePpm = vi.fn(async (_paths, _log, _page, _source, outputPath, dpi) => {
        renderPpmDpis.push(dpi);
        await writeFile(`${outputPath.replace(/\.ppm$/u, '')}.ppm`, ppmWithDimensions(1, 1));
    });
    let manifestDpi: number | undefined;
    let manifestAnalysisDpi: number | undefined;
    let routingUsesCanonicalInput = false;
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            pages: Array<{
                inputPath: string;
                analysisInputPath?: string;
                analysisDpi?: number;
                options: {dpi: number};
            }>;
        };
        manifestDpi = manifest.pages[0]?.options.dpi;
        manifestAnalysisDpi = manifest.pages[0]?.analysisDpi;
        routingUsesCanonicalInput = manifest.pages[0]?.analysisInputPath !== manifest.pages[0]?.inputPath;
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });

    await previewOf(createRenderingScenarioOwner(deps), sender(), {
        ...request,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
        layoutDetectionComplete: true,
    });

    expect(renderDpis).toEqual([150]);
    expect(renderPpmDpis).toEqual([300]);
    expect(manifestDpi).toBe(300);
    expect(manifestAnalysisDpi).toBe(150);
    expect(routingUsesCanonicalInput).toBe(true);
}

export async function scenarioRendersOnlyTheRequestedZoomRegionAtTrueOutputDPIWithinTheTileBudget(): Promise<void> {
    const {deps} = await previewDependencies();
    const renderCalls: Array<{
        dpi: number;
        crop?: {
            x: number;
            y: number;
            width: number;
            height: number;
        };
    }> = [];
    deps.detectSourceDpi = vi.fn(async () => 300);
    deps.renderPage = vi.fn(async (_paths, _log, _page, _source, outputPath, dpi, _environment, _signal, crop) => {
        renderCalls.push({
            dpi,
            ...(crop === undefined ? {} : {crop}),
        });
        await writeFile(
            outputPath,
            pngWithDimensions(crop?.width ?? Math.round((1_000 * dpi) / 150), crop?.height ?? Math.round((1_500 * dpi) / 150)),
        );
    });
    deps.renderPagePpm = vi.fn(async (_paths, _log, _page, _source, outputPath, dpi, _environment, _signal, crop) => {
        renderCalls.push({
            dpi,
            ...(crop === undefined ? {} : {crop}),
        });
        await writeFile(
            outputPath,
            ppmWithDimensions(crop?.width ?? Math.round((1_000 * dpi) / 150), crop?.height ?? Math.round((1_500 * dpi) / 150)),
        );
    });
    const originalSidecar = deps.runSidecar;
    let manifestOptions: Record<string, unknown> | undefined;
    let detailPlan: TDetailPreviewManifest['pages'][number]['detailRenderPlan'];
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as TDetailPreviewManifest;
        manifestOptions = manifest.pages[0]?.options;
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
        const output = manifest.pages[0]!.outputs[0]!;
        const metadata = JSON.parse(await readFile(output.metadataPath, 'utf8')) as Record<string, unknown>;
        detailPlan = manifest.pages[0]?.detailRenderPlan;
        if (!detailPlan) {
            await writeFile(output.outputPath, pngWithDimensions(1_000, 1_500));
            await writeFile(
                output.metadataPath,
                JSON.stringify({
                    ...metadata,
                    sourceRegion: {
                        xPx: 0,
                        yPx: 0,
                        widthPx: 1_000,
                        heightPx: 1_500,
                    },
                    contentBox: {
                        xPx: 0,
                        yPx: 0,
                        widthPx: 1_000,
                        heightPx: 1_500,
                    },
                    outputWidthPx: 1_000,
                    outputHeightPx: 1_500,
                    canvasWidthPx: 1_000,
                    canvasHeightPx: 1_500,
                    inputWidthPx: 1_000,
                    inputHeightPx: 1_500,
                }),
            );
            return;
        }
        const region = detailPlan.renderRegion;
        const renderDpi = Number(manifestOptions?.dpi ?? 150);
        const outputWidthPx = Math.round((1_000 * renderDpi) / 150);
        const outputHeightPx = Math.round((1_500 * renderDpi) / 150);
        await writeFile(output.outputPath, pngWithDimensions(region.widthPx, region.heightPx));
        await writeFile(
            output.metadataPath,
            JSON.stringify({
                ...metadata,
                outputWidthPx,
                outputHeightPx,
                canvasWidthPx: outputWidthPx,
                canvasHeightPx: outputHeightPx,
                sourceDpi: 300,
                renderDpi,
                requestedRenderDpi: Number(manifestOptions?.requestedRenderDpi ?? renderDpi),
                renderRegion: region,
            }),
        );
    });

    const service = createRenderingScenarioOwner(deps);
    const previewSender = sender();
    const matchedRequest = {
        ...request,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
    };
    const {basePreviewId} = await previewOf(service, previewSender, matchedRequest);
    const result = await previewOf(service, previewSender, {
        ...matchedRequest,
        detail: {
            basePreviewId: basePreviewId!,
            viewports: {
                full: {
                    xNormalized: 0.25,
                    yNormalized: 0.2,
                    widthNormalized: 0.5,
                    heightNormalized: 0.45,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'bw',
        },
    });

    expect(renderCalls).toHaveLength(2);
    expect(renderCalls[0]).toEqual({dpi: 150});
    expect(renderCalls[1]).toMatchObject({
        dpi: 511,
        crop: {
            x: expect.any(Number),
            y: expect.any(Number),
            width: expect.any(Number),
            height: expect.any(Number),
        },
    });
    expect(renderCalls[1]!.crop!.width * renderCalls[1]!.crop!.height).toBeLessThan(4_000 * 6_000);
    expect(result.rawWidthPx * result.rawHeightPx).toBeLessThanOrEqual(4_000_000);
    const detailPng = new DataView(
        result.outputs[0]!.imageData.buffer,
        result.outputs[0]!.imageData.byteOffset,
        result.outputs[0]!.imageData.byteLength,
    );
    expect(detailPng.getUint32(16) * detailPng.getUint32(20)).toBeLessThanOrEqual(4_000_000);
    expect(manifestOptions).toMatchObject({
        sourceDpi: 300,
        dpi: 511,
        requestedRenderDpi: 600,
        outputMode: 'bw',
        matchPageSize: false,
    });
    expect(manifestOptions).not.toHaveProperty('renderCrop');
    expect(detailPlan?.sourceCrop).toEqual({
        xPx: renderCalls[1]!.crop!.x,
        yPx: renderCalls[1]!.crop!.y,
        widthPx: renderCalls[1]!.crop!.width,
        heightPx: renderCalls[1]!.crop!.height,
    });
    const detailedWidth = Math.round((1_000 * 511) / 150);
    const detailedHeight = Math.round((1_500 * 511) / 150);
    expect(detailPlan!.renderRegion.widthPx / detailedWidth).toBeLessThanOrEqual(0.5 + 1 / detailedWidth);
    expect(detailPlan!.renderRegion.heightPx / detailedHeight).toBeLessThanOrEqual(0.45 + 1 / detailedHeight);
    expect((detailPlan!.renderRegion.xPx + detailPlan!.renderRegion.widthPx / 2) / detailedWidth).toBeCloseTo(0.5, 2);
    expect((detailPlan!.renderRegion.yPx + detailPlan!.renderRegion.heightPx / 2) / detailedHeight).toBeCloseTo(0.425, 2);
    expect(result.outputs[0]?.metadata).toMatchObject({
        renderDpi: 511,
        requestedRenderDpi: 600,
        renderRegion: {
            xPx: expect.any(Number),
            yPx: expect.any(Number),
            widthPx: expect.any(Number),
            heightPx: expect.any(Number),
        },
    });

    const budgetedResult = await previewOf(service, previewSender, {
        ...matchedRequest,
        detail: {
            basePreviewId: basePreviewId!,
            viewports: {
                full: {
                    xNormalized: 0,
                    yNormalized: 0,
                    widthNormalized: 1,
                    heightNormalized: 1,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'bw',
        },
    });
    expect(renderCalls[2]?.dpi).toBe(242);
    expect(manifestOptions).toMatchObject({
        dpi: 242,
        sourceDpi: 300,
        requestedRenderDpi: 600,
    });
    expect(detailPlan?.renderRegion).toEqual({
        xPx: 0,
        yPx: 0,
        widthPx: 1_613,
        heightPx: 2_420,
    });
    expect(budgetedResult.outputs[0]?.metadata).toMatchObject({
        outputWidthPx: 1_613,
        outputHeightPx: 2_420,
        renderDpi: 242,
        requestedRenderDpi: 600,
        renderRegion: {
            xPx: 0,
            yPx: 0,
            widthPx: 1_613,
            heightPx: 2_420,
        },
    });

    const mixedFallback = await previewOf(service, previewSender, {
        ...matchedRequest,
        detail: {
            basePreviewId: basePreviewId!,
            viewports: {
                full: {
                    xNormalized: 0.25,
                    yNormalized: 0.2,
                    widthNormalized: 0.5,
                    heightNormalized: 0.45,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'mixed',
        },
    });
    expect(renderCalls[3]).toEqual({dpi: 204});
    expect(detailPlan).toBeUndefined();
    expect(manifestOptions).toMatchObject({
        dpi: 204,
        sourceDpi: 300,
        requestedRenderDpi: 600,
        outputMode: 'mixed',
    });
    expect(mixedFallback.outputs).toHaveLength(1);
    expect(mixedFallback.outputs[0]?.metadata.renderRegion).toBeUndefined();

    const manualZoneOptions = {
        ...request.options,
        pageOverrides: {
            '1': {
                rotationDegrees: 0 as const,
                layoutOverride: 'auto' as const,
                excluded: false,
                manualSplit: null,
                manualZones: {
                    picture: [
                        {
                            layer: 'painter2' as const,
                            polygon: {
                                points: [
                                    {
                                        xNormalized: 0.25,
                                        yNormalized: 0.25,
                                    },
                                    {
                                        xNormalized: 0.75,
                                        yNormalized: 0.25,
                                    },
                                    {
                                        xNormalized: 0.75,
                                        yNormalized: 0.75,
                                    },
                                ],
                                rotationDegrees: 0 as const,
                            },
                        },
                    ],
                    fill: [],
                },
            },
        },
    };
    const manualZoneBase = await previewOf(service, previewSender, {
        ...matchedRequest,
        options: manualZoneOptions,
    });
    const manualZoneFallback = await previewOf(service, previewSender, {
        ...matchedRequest,
        options: manualZoneOptions,
        detail: {
            basePreviewId: manualZoneBase.basePreviewId!,
            viewports: {
                full: {
                    xNormalized: 0.25,
                    yNormalized: 0.2,
                    widthNormalized: 0.5,
                    heightNormalized: 0.45,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'bw',
        },
    });
    expect(renderCalls).toHaveLength(4);
    expect(detailPlan).toBeUndefined();
    expect(manualZoneFallback).not.toHaveProperty('rawImageData');
    expect(manifestOptions).toMatchObject({
        dpi: 204,
        outputMode: 'bw',
    });
    expect(manualZoneFallback.outputs[0]?.metadata.renderRegion).toBeUndefined();
}

export async function scenarioHandsTheDetailTileToTheSidecarThroughTheSharedRasterHandoff(): Promise<void> {
    const {dir, deps} = await previewDependencies();
    deps.detectSourceDpi = vi.fn(async () => 300);
    deps.renderPage = vi.fn(async (_paths, _log, _page, _source, outputPath, dpi, _environment, _signal, crop) => {
        await writeFile(
            outputPath,
            pngWithDimensions(crop?.width ?? Math.round((1_000 * dpi) / 150), crop?.height ?? Math.round((1_500 * dpi) / 150)),
        );
    });
    const originalSidecar = deps.runSidecar;
    let detailPlan: TDetailPreviewManifest['pages'][number]['detailRenderPlan'];
    let tileInputPath: string | undefined;
    let tileInputBytes: Buffer | undefined;
    let baseCleanedRasterBytes: Buffer | undefined;
    const baseMetadataPaths: string[] = [];
    const baseCleanedRasterPaths: string[] = [];
    const sidecarRoots: Array<string | undefined> = [];
    const detailManifestPaths: string[] = [];
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress, options) => {
        sidecarRoots.push(options?.allowedPathRoot);
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as TDetailPreviewManifest & {pages: Array<{inputPath: string}>};
        await originalSidecar(binary, manifestPath, signal, log, onProgress, options);
        const page = manifest.pages[0]!;
        const output = page.outputs[0]!;
        const metadata = JSON.parse(await readFile(output.metadataPath, 'utf8')) as Record<string, unknown>;
        detailPlan = page.detailRenderPlan;
        if (!detailPlan) {
            await writeFile(output.outputPath, pngWithDimensions(1_000, 1_500));
            await writeFile(
                output.metadataPath,
                JSON.stringify({
                    ...metadata,
                    sourceRegion: {
                        xPx: 0,
                        yPx: 0,
                        widthPx: 1_000,
                        heightPx: 1_500,
                    },
                    contentBox: {
                        xPx: 0,
                        yPx: 0,
                        widthPx: 1_000,
                        heightPx: 1_500,
                    },
                    outputWidthPx: 1_000,
                    outputHeightPx: 1_500,
                    canvasWidthPx: 1_000,
                    canvasHeightPx: 1_500,
                    inputWidthPx: 1_000,
                    inputHeightPx: 1_500,
                }),
            );
            return;
        }
        detailManifestPaths.push(manifestPath);
        if (detailPlan.baseMetadataPath !== undefined) {
            baseMetadataPaths.push(detailPlan.baseMetadataPath);
        }
        if (detailPlan.baseCleanedRasterPath !== undefined) {
            baseCleanedRasterPaths.push(detailPlan.baseCleanedRasterPath);
        }
        tileInputPath = page.inputPath;
        tileInputBytes = await readFile(page.inputPath);
        baseCleanedRasterBytes = detailPlan.baseCleanedRasterPath ? await readFile(detailPlan.baseCleanedRasterPath) : undefined;
        const region = detailPlan.renderRegion;
        await writeFile(output.outputPath, pngWithDimensions(region.widthPx, region.heightPx));
        await writeFile(
            output.metadataPath,
            JSON.stringify({
                ...metadata,
                outputWidthPx: 4_000,
                outputHeightPx: 6_000,
                canvasWidthPx: 4_000,
                canvasHeightPx: 6_000,
                sourceDpi: 300,
                renderDpi: 300,
                requestedRenderDpi: 300,
                renderRegion: region,
            }),
        );
    });

    const service = createRenderingScenarioOwner(deps);
    const previewSender = sender();
    const baseResult = await previewOf(service, previewSender, request);
    const result = await previewOf(service, previewSender, {
        ...request,
        detail: {
            basePreviewId: baseResult.basePreviewId!,
            viewports: {
                full: {
                    xNormalized: 0.25,
                    yNormalized: 0.2,
                    widthNormalized: 0.5,
                    heightNormalized: 0.45,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'bw',
        },
    });

    // Both lanes have to have produced something first. The base raster and
    // the render region below are compared against the plan the detail lane
    // published, and two absent values agree with each other.
    expect(baseResult.outputs).not.toHaveLength(0);
    expect(result.outputs).not.toHaveLength(0);
    expect(detailPlan).toBeDefined();
    // The tile crop is sidecar input only: it reaches native raw, and the
    // dimensions the render plan carries come from that raw header.
    expect(tileInputPath).toMatch(/\.ppm$/);
    const decoded = decodePpm(tileInputBytes!);
    expect(detailPlan?.sourceCrop).toMatchObject({
        widthPx: decoded.width,
        heightPx: decoded.height,
    });
    expect(decoded.pixels.equals(rasterPixels(decoded.width, decoded.height))).toBe(true);
    expect(detailPlan?.baseCleanedRasterPath).toMatch(/\.png$/);
    expect(baseCleanedRasterBytes).toEqual(Buffer.from(baseResult.outputs[0]!.imageData));
    expect(result).not.toHaveProperty('rawImageData');
    expect(vi.mocked(deps.renderPagePpm).mock.calls).toHaveLength(1);
    expect(vi.mocked(deps.renderPagePpm).mock.calls[0]?.[8]).toEqual({
        x: expect.any(Number),
        y: expect.any(Number),
        width: decoded.width,
        height: decoded.height,
    });
    // The base page still renders in the format the renderer displays.
    expect(vi.mocked(deps.renderPage).mock.calls.map((call) => call[8])).toEqual([undefined]);
    expect(result.outputs[0]?.metadata.renderRegion).toEqual(detailPlan?.renderRegion);

    const secondDetail = await previewOf(service, previewSender, {
        ...request,
        requestId: requireRequestId('detail-second-tile'),
        detail: {
            basePreviewId: baseResult.basePreviewId!,
            viewports: {
                full: {
                    xNormalized: 0.5,
                    yNormalized: 0.2,
                    widthNormalized: 0.25,
                    heightNormalized: 0.45,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'bw',
        },
    });

    expect(secondDetail).not.toHaveProperty('rawImageData');
    expect(deps.detectSourceDpi).toHaveBeenCalledOnce();
    expect(vi.mocked(deps.renderPagePpm).mock.calls).toHaveLength(2);
    expect(baseMetadataPaths).toHaveLength(2);
    expect(baseCleanedRasterPaths).toHaveLength(2);
    expect(new Set(baseMetadataPaths).size).toBe(1);
    expect(new Set(baseCleanedRasterPaths).size).toBe(1);
    // Every product sidecar call — ordinary preview and detail alike —
    // constrains native to the injected temp root, and the builder that
    // wrote each manifest checked its paths against that same root.
    expect(sidecarRoots.length).toBeGreaterThanOrEqual(3);
    expect(new Set(sidecarRoots)).toEqual(new Set([dir]));
    // The retained base-analysis raster a detail tile reuses sits beside
    // the detail scratch, not inside it: the wider temp root is what keeps
    // it admissible.
    expect(isPathWithinRoot(baseCleanedRasterPaths[0]!, dir)).toBe(true);
    expect(detailManifestPaths.length).toBeGreaterThan(0);
    expect(isPathWithinRoot(baseCleanedRasterPaths[0]!, dirname(detailManifestPaths[0]!))).toBe(false);
    await service.dispose();
    await expect(stat(baseCleanedRasterPaths[0]!)).rejects.toMatchObject({code: 'ENOENT'});
}

export async function scenarioKeepsARecentlyReadBaseAnalysisWhilePruningAStaleEntry(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.getPageCount = vi.fn(async () => 33);
    const service = createRenderingScenarioOwner(deps);
    const previewSender = sender();
    const baseRequest = {
        ...request,
        options: {
            ...request.options,
            matchPageSize: false,
        },
    };
    const basePreviewIds = new Map<number, string>();
    const detailRequest = (pageNumber: number, requestId: string): IScanCleanupPreviewRequest => ({
        ...baseRequest,
        pageNumber: requirePageNumber(pageNumber),
        requestId: requireRequestId(requestId),
        detail: {
            basePreviewId: basePreviewIds.get(pageNumber)!,
            viewports: {
                full: {
                    xNormalized: 0,
                    yNormalized: 0,
                    widthNormalized: 1,
                    heightNormalized: 1,
                    rotationDegrees: 0,
                },
            },
            outputMode: 'bw',
        },
    });

    for (let pageNumber = 1; pageNumber <= 32; pageNumber += 1) {
        const base = await previewOf(service, previewSender, {
            ...baseRequest,
            pageNumber: requirePageNumber(pageNumber),
            requestId: requireRequestId(`base-${String(pageNumber)}`),
        });
        basePreviewIds.set(pageNumber, base.basePreviewId!);
    }
    await expect(previewOf(service, previewSender, detailRequest(1, 'touch-page-1'))).resolves.toMatchObject({pageNumber: 1});
    await previewOf(service, previewSender, {
        ...baseRequest,
        pageNumber: requirePageNumber(33),
        requestId: requireRequestId('base-33'),
    });

    await expect(previewOf(service, previewSender, detailRequest(1, 'verify-page-1'))).resolves.toMatchObject({pageNumber: 1});
    // The evicted base is a typed outcome the renderer rebuilds from, not an error.
    await expect(service.preview(previewSender, detailRequest(2, 'verify-page-2'))).resolves.toEqual({canceled: true, staleBase: true});
    await service.dispose();
}

export async function scenarioProbesOnlyTheRequestedPageForTheFirstPreviewRasterStructure(): Promise<void> {
    const {deps} = await previewDependencies();
    const probedPages: number[][] = [];
    deps.detectRasterPages = vi.fn(async (_sourcePdfPath, _signal, pageNumbers) => {
        probedPages.push([...pageNumbers]);
        return createScanCleanupPageRasterSource({pages: pageNumbers});
    });

    await previewOf(createRenderingScenarioOwner(deps), sender(), request);

    expect(deps.detectRasterPages).toHaveBeenCalledOnce();
    expect(probedPages).toEqual([[1]]);
}

export async function scenarioKeepsIntrinsicPageCanvasesWhenTheDocumentGeometryCannotBeRead(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.getPageSizes = vi.fn(async () => []);
    const originalSidecar = deps.runSidecar;
    let matchPageSize: boolean | undefined;
    let documentCanvas: unknown;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            documentCanvas?: unknown;
            pages: Array<{options: {matchPageSize: boolean}}>;
        };
        matchPageSize = manifest.pages[0]?.options.matchPageSize;
        documentCanvas = manifest.documentCanvas;
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });

    const result = await previewOf(createRenderingScenarioOwner(deps), sender(), request);

    expect(matchPageSize).toBe(false);
    expect(documentCanvas).toBeUndefined();
    expect(result.outputs[0]?.metadata).toMatchObject({
        canvasWidthPx: 1,
        canvasHeightPx: 1,
    });
}

export async function scenarioPresentsAClassifiedSpreadOnAHalfSheetCanvasWithoutForcingAnUnmeasuredCut(): Promise<void> {
    const {deps} = await previewDependencies();
    // A document of spread sheets: every sheet carries two book pages.
    deps.getPageSizes = vi.fn(async () =>
        DOCUMENT_PAGE_SIZES.map((pageSize) => ({
            ...pageSize,
            widthPoints: 1_224,
        })),
    );
    const originalSidecar = deps.runSidecar;
    let documentCanvas: unknown;
    let observedPageLayout: unknown;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            documentCanvas?: unknown;
            pages: Array<{options: {layout: string}}>;
        };
        documentCanvas = manifest.documentCanvas;
        observedPageLayout = manifest.pages[0]?.options.layout;
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });
    const service = createRenderingScenarioOwner(deps);

    // Nothing has classified the document yet. The authoritative planner
    // still treats each unknown as a whole sheet, but the provisional
    // preview stays intrinsic rather than presenting that conservative
    // landscape frame as the cleaned page size.
    await previewOf(service, sender(), request);
    expect(documentCanvas).toBeUndefined();

    // Once the caller knows these are spreads, the frame is the half sheet
    // each output actually carries. The classification is sufficient for
    // document-canvas geometry, but it must not become a destructive
    // force-two-page instruction without the measured cutter evidence.
    await previewOf(service, sender(), {
        ...request,
        pageNumber: requirePageNumber(2),
        layoutByPage: {
            '1': 'two-page-spread',
            '2': 'two-page-spread',
            '3': 'two-page-spread',
        },
    });
    // The grid is the document's own resolution. The sheet these halves
    // come from is rendered below it so its raster stays inside the
    // preview pixel budget, but that bound belongs to the raster and not
    // to the rectangle the run will produce.
    expect(documentCanvas).toEqual({
        widthPoints: 612,
        heightPoints: 792,
        widthPx: 1_275,
        heightPx: 1_650,
    });
    expect(observedPageLayout).toBe('auto');
}

export async function scenarioReusesTheDetectedOutputModeForAnAutomaticPreview(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalSidecar = deps.runSidecar;
    let outputMode: unknown;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{options: {outputMode: string}}>};
        outputMode = manifest.pages[0]?.options.outputMode;
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });

    await previewOf(createRenderingScenarioOwner(deps), sender(), {
        ...request,
        options: {
            ...request.options,
            outputMode: 'auto',
        },
        outputModeRecommendation: 'bw',
    });

    expect(outputMode).toBe('bw');
}

export async function scenarioDoesNotTurnACanceledTrustedLayerExtractionIntoARasterFallback(): Promise<void> {
    const {deps} = await previewDependencies();
    // Page 1 proves its own layers show it, as conversion requires before it
    // reuses them: the 1000x1400 px, 150 DPI image fills a zero-origin page.
    const provenPages = DOCUMENT_PAGE_SIZES.map((page) =>
        page.pageNumber !== 1
            ? page
            : {
                  ...page,
                  widthPoints: 480,
                  heightPoints: 672,
                  mediaXPoints: 0,
                  mediaYPoints: 0,
                  mediaWidthPoints: 480,
                  mediaHeightPoints: 672,
                  allImagesPageAligned: true,
                  dominantImageWidthPx: 1_000,
                  dominantImageHeightPx: 1_400,
                  dominantImageWidthPoints: 480,
                  dominantImageHeightPoints: 672,
              },
    );
    deps.getPageSizes = vi.fn(async () => provenPages);
    deps.getPageSizeStore = vi.fn(async () => createArrayBackedPdfPageSizeStore(provenPages));
    deps.detectRasterPages = vi.fn(async () =>
        createScanCleanupPageRasterSource({
            pages: [1],
            bilevelLayerPages: [1],
            backgroundDpiByPage: new Map([[1, 100]]),
        }),
    );
    const extractionEntered = Promise.withResolvers<undefined>();
    deps.extractMrcLayers = vi.fn(async (_sourcePdfPath, _pageNumber, _selectionMaskOutputPath, _backgroundOutputPath, signal) => {
        extractionEntered.resolve(undefined);
        await waitForRelease(Promise.withResolvers<never>().promise, signal);
        return null;
    });
    deps.runSidecar = vi.fn(async () => undefined);
    const service = createRenderingScenarioOwner(deps);
    const previewSender = sender();
    const pending = previewOf(service, previewSender, {
        ...request,
        options: {
            ...request.options,
            outputMode: 'auto',
        },
        outputModeRecommendation: 'mixed',
    });
    await extractionEntered.promise;

    expect(service.cancel(previewSender, request)).toBe(true);
    await expect(pending).rejects.toMatchObject({name: 'AbortError'});
    expect(deps.runSidecar).not.toHaveBeenCalled();
}

export async function scenarioReusesBaseGeometryForDetailAfterDetectionResolvesAuto(): Promise<void> {
    const {service} = await previewFixture();
    const previewSender = sender();
    const automaticRequest = {
        ...request,
        requestId: requireRequestId('recommended-base'),
        options: {
            ...request.options,
            outputMode: 'auto' as const,
        },
        outputModeRecommendation: 'color' as const,
    };
    const {basePreviewId} = await previewOf(service, previewSender, automaticRequest);
    const {outputModeRecommendation: _outputModeRecommendation, ...detailBase} = automaticRequest;

    await expect(
        previewOf(service, previewSender, {
            ...detailBase,
            requestId: requireRequestId('recommended-detail'),
            detail: {
                basePreviewId: basePreviewId!,
                viewports: {
                    full: {
                        xNormalized: 0,
                        yNormalized: 0,
                        widthNormalized: 1,
                        heightNormalized: 1,
                        rotationDegrees: 0,
                    },
                },
                outputMode: 'color',
            },
        }),
    ).resolves.toMatchObject({
        pageNumber: 1,
        outputs: [{metadata: {outputMode: 'color'}}],
    });
}

export async function scenarioRendersAMatchedLosslessPageTheFinalRunCannotKeepLossless(): Promise<void> {
    const {deps} = await previewDependencies();
    // The document was scanned at two scales, and both pages carry their own
    // raster: matched page size cannot put them on one grid without
    // re-rendering, so the run will render — and so must the preview.
    deps.getPageSizeStore = vi.fn(async () =>
        createArrayBackedPdfPageSizeStore([
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
            },
            {
                pageNumber: requirePageNumber(2),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 306,
                heightPoints: 396,
                rotation: 0,
            },
            {
                pageNumber: requirePageNumber(3),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
            },
        ]),
    );
    deps.detectRasterPages = vi.fn(async () => createScanCleanupPageRasterSource({pages: [1, 2]}));
    const originalSidecar = deps.runSidecar;
    const operations: Array<string | undefined> = [];
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {operation?: string};
        operations.push(manifest.operation);
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });
    const losslessRequest = {
        ...request,
        options: {
            ...request.options,
            crop: false,
            preserveOriginalQuality: true,
        },
    };

    const result = await previewOf(createRenderingScenarioOwner(deps), sender(), losslessRequest);

    // A cleaned raster, not an analysis-only answer that shows the page as
    // it arrived and calls that the output.
    expect(operations).toEqual(['render']);
    expect(result.outputs[0]?.metadata).toMatchObject({canvasScope: 'page'});
    expect(deps.detectRasterPages).toHaveBeenCalledOnce();
    expect(deps.detectRasterPages).toHaveBeenCalledWith(
        request.sourcePdfPath,
        expect.any(AbortSignal),
        [1, 2, 3],
        undefined,
        expect.objectContaining({sourcePath: request.sourcePdfPath}),
    );
}

export async function scenarioKeepsAMatchedLosslessPageLosslessWhenTheDocumentSharesOneGrid(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.detectRasterPages = vi.fn(async () => createScanCleanupPageRasterSource({pages: [1, 2, 3]}));
    const originalSidecar = deps.runSidecar;
    const operations: Array<string | undefined> = [];
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {operation?: string};
        operations.push(manifest.operation);
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });

    await previewOf(createRenderingScenarioOwner(deps), sender(), {
        ...request,
        options: {
            ...request.options,
            preserveOriginalQuality: true,
        },
    });

    // Every page of this document is the canvas already, so nothing has to
    // be resampled and the original pixels are what the run will publish.
    expect(operations).toEqual(['analyze']);
}

export async function scenarioPublishesTheMatchedSizeReviewWithALosslessBasePreview(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.detectRasterPages = vi.fn(async () => createScanCleanupPageRasterSource({pages: [1, 2, 3]}));
    const originalSidecar = deps.runSidecar;
    const operations: Array<string | undefined> = [];
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {operation?: string};
        operations.push(manifest.operation);
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });

    const result = await previewOf(createRenderingScenarioOwner(deps), sender(), {
        ...request,
        layoutDetectionComplete: true,
        options: {
            ...request.options,
            preserveOriginalQuality: true,
        },
    });

    // The original pixels need no resampling, and the base preview still
    // names what sets the matched size.
    expect(operations).toEqual(['analyze']);
    expect(result.matchedSizeReview).toMatchObject({
        identity: {ownerId: request.ownerId, documentRevision: request.documentRevision},
        settled: true,
    });
}

export async function scenarioUsesAnalysisOnlyOutputMetadataForTheLosslessOriginalPagePreview(): Promise<void> {
    const {deps} = await previewDependencies();
    let manifestOptions: Record<string, unknown> | null = null;
    let classifyOnly = false;
    deps.runSidecar = vi.fn(async (_binary, manifestPath) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            operation?: string;
            pages: Array<{
                pageMetadataPath: string;
                options: Record<string, unknown>;
            }>;
        };
        classifyOnly = manifest.operation === 'analyze';
        manifestOptions = manifest.pages[0]!.options;
        await writeFile(
            manifest.pages[0]!.pageMetadataPath,
            JSON.stringify({
                canvasScope: 'page',
                layoutClassification: 'two-page-spread',
                layoutConfidence: 0.94,
                cutterXPx: 1,
                rotationDegrees: 0,
                excluded: false,
                blankOutputsSkipped: 0,
                outputCount: 2,
                outputs: [
                    {
                        half: 'left',
                        sourceRegion: {
                            xPx: 0,
                            yPx: 0,
                            widthPx: 120,
                            heightPx: 80,
                        },
                        contentBox: {
                            xPx: 0,
                            yPx: 0,
                            widthPx: 120,
                            heightPx: 80,
                        },
                        cropRect: {
                            xPx: 0,
                            yPx: 0,
                            widthPx: 120,
                            heightPx: 80,
                        },
                        appliedMargins: {
                            leftPx: 0,
                            topPx: 0,
                            rightPx: 0,
                            bottomPx: 0,
                        },
                        inputWidthPx: 120,
                        inputHeightPx: 80,
                    },
                    {
                        half: 'right',
                        sourceRegion: {
                            xPx: 1,
                            yPx: 0,
                            widthPx: 1,
                            heightPx: 1,
                        },
                        contentBox: null,
                        cropRect: {
                            xPx: 1,
                            yPx: 0,
                            widthPx: 1,
                            heightPx: 1,
                        },
                        appliedMargins: {
                            leftPx: 0,
                            topPx: 0,
                            rightPx: 0,
                            bottomPx: 0,
                        },
                        inputWidthPx: 2,
                        inputHeightPx: 1,
                    },
                ],
            }),
        );
    });

    const result = await previewOf(createRenderingScenarioOwner(deps), sender(), {
        ...request,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
        options: {
            ...request.options,
            preserveOriginalQuality: true,
            thickness: 4,
            skipBlankPages: true,
        },
    });

    expect(classifyOnly).toBe(true);
    expect(manifestOptions).toMatchObject({
        outputMode: 'color',
        thickness: 0,
        despeckle: false,
        skipBlankPages: false,
        experimental: {autoDewarp: false},
    });
    expect(result).toMatchObject({
        outputs: [
            {
                metadata: {
                    half: 'left',
                    outputWidthPx: 120,
                    outputHeightPx: 80,
                    resamplePasses: 0,
                },
            },
            {
                metadata: {
                    half: 'right',
                    resamplePasses: 0,
                },
            },
        ],
    });
}

export async function scenarioMatchesProvisionalPreviewsFromKnownPagesWithoutGuessingUnknownLayouts(): Promise<void> {
    const {deps} = await previewDependencies();
    deps.getPageSizes = vi.fn(async () =>
        DOCUMENT_PAGE_SIZES.map((page) => ({
            ...page,
            widthPoints: page.widthPoints * 2,
        })),
    );
    const analysis = Promise.withResolvers<undefined>();
    const previewCanvases: unknown[] = [];
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            documentCanvas?: unknown;
            pages: unknown[];
        };
        // The detect-all manifest reads every page at once; anything else
        // is a preview of the page the user is looking at.
        if (manifest.pages.length > 1) {
            await waitForRelease(analysis.promise, signal);
            await writeDetectionMetadata(manifestPath);
            for (const pageNumber of [1, 2, 3]) {
                await onProgress({
                    stage: 'page-complete',
                    completedPages: pageNumber,
                    totalPages: 3,
                    pageNumber,
                    classification: 'single-uncut-page',
                    confidence: 0.9,
                });
            }
            return;
        }
        previewCanvases.push(manifest.documentCanvas);
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });
    const service = scanCleanupPreviewLifecycle(deps);
    const owner = sender();
    const matched = {
        ...request,
        options: {
            ...request.options,
            matchPageSize: true,
        },
    };

    // Before any detection has been asked for.
    await previewOf(service, owner, matched);
    const started = await service.detectAll(owner, {
        ...detectionRequest,
        options: matched.options,
    });
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('running'));
    // While the job is still reading the scan.
    await previewOf(service, owner, {
        ...matched,
        pageNumber: requirePageNumber(2),
        layoutByPage: {'1': 'two-page-spread'},
    });
    // Another page's interim single verdict is only one provisional
    // outlier. It must not put the already-proven spread leaves back onto
    // the full landscape sheet.
    await previewOf(service, owner, {
        ...matched,
        pageNumber: requirePageNumber(3),
        layoutByPage: {
            '1': 'two-page-spread',
            '2': 'two-page-spread',
            '3': 'single-uncut-page',
        },
    });
    analysis.resolve(undefined);
    await vi.waitFor(() => expect(service.getDetectionJobState(owner, started.jobId, detectionRequest)?.status).toBe('completed'));
    // And once it has measured every content crop.
    await previewOf(service, owner, {
        ...matched,
        pageNumber: requirePageNumber(1),
        layoutDetectionComplete: true,
        layoutByPage: {
            '1': 'two-page-spread',
            '2': 'two-page-spread',
            '3': 'single-uncut-page',
        },
    });

    expect(previewCanvases).toEqual([
        undefined,
        {
            widthPoints: 612,
            heightPoints: 792,
            widthPx: 1_275,
            heightPx: 1_650,
        },
        {
            widthPoints: 612,
            heightPoints: 792,
            widthPx: 1_275,
            heightPx: 1_650,
        },
        // Settled: the two spreads give four leaves beside one single sheet,
        // so the leaves hold the paper and the single is fitted onto it.
        {
            widthPoints: 612,
            heightPoints: 792,
            widthPx: 1_275,
            heightPx: 1_650,
        },
    ]);
    expect(deps.getPageSizeStore).toHaveBeenCalledOnce();
    await service.dispose();
}

export async function scenarioLeavesEveryPageItsOwnCropWhenPageSizesAreNotMatched(): Promise<void> {
    const {deps} = await previewDependencies();
    const previewCanvases: unknown[] = [];
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {documentCanvas?: unknown};
        previewCanvases.push(manifest.documentCanvas);
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });
    const service = createRenderingScenarioOwner(deps);
    const owner = sender();

    await previewOf(service, owner, {
        ...request,
        options: {
            ...request.options,
            matchPageSize: false,
        },
    });

    expect(previewCanvases).toEqual([undefined]);
    expect(deps.getPageSizeStore).toHaveBeenCalledOnce();
}

export async function scenarioPreviewsWithoutMatchingWhenItCannotMeasureAndMeasuresAgainNextTime(): Promise<void> {
    const {deps} = await previewDependencies();
    let measurements = 0;
    deps.getPageSizes = vi.fn(async () => {
        measurements += 1;
        if (measurements === 1) {
            throw new Error('evb-pdf-page-ops is unavailable');
        }
        return DOCUMENT_PAGE_SIZES;
    });
    const canvases: unknown[] = [];
    const matched: Array<boolean | undefined> = [];
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            documentCanvas?: unknown;
            pages: Array<{options: {matchPageSize: boolean}}>;
        };
        canvases.push(manifest.documentCanvas);
        matched.push(manifest.pages[0]?.options.matchPageSize);
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });
    const service = createRenderingScenarioOwner(deps);
    const owner = sender();
    const settledRequest = {
        ...request,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
    };

    // Geometry is what matching needs and the only thing that needs it, so
    // a document nothing can measure is still cleaned and previewed — with
    // matching off for the request and the page saying so, rather than the
    // whole preview failing over page sizes.
    const unmatched = await previewOf(service, owner, settledRequest);

    expect(unmatched.pageNumber).toBe(1);
    expect(matched).toEqual([false]);
    expect(canvases).toEqual([undefined]);
    expect(unmatched.outputs[0]?.metadata.warnings.some((warning) => /Matched page size is off/u.test(warning))).toBe(true);

    // The failure is not remembered: it was the measurement's, not the
    // document's, so the next request measures again and matches.
    const recovered = await previewOf(service, owner, settledRequest);

    expect(recovered.pageNumber).toBe(1);
    expect(canvases).toEqual([undefined, DOCUMENT_CANVAS]);
    expect(matched).toEqual([false, true]);
    expect(recovered.outputs[0]?.metadata.warnings.some((warning) => /Matched page size is off/u.test(warning))).toBe(false);
    expect(measurements).toBe(2);
}

export async function scenarioMeasuresUnderTheDocumentRatherThanUnderTheRequestThatAskedFirst(): Promise<void> {
    const {deps} = await previewDependencies();
    const measuring = Promise.withResolvers<undefined>();
    const releaseMeasurement = Promise.withResolvers<undefined>();
    let measurementSignal: AbortSignal | undefined;
    deps.getPageSizes = vi.fn(async (_path, measureOptions) => {
        measurementSignal = measureOptions?.signal;
        measuring.resolve(undefined);
        await releaseMeasurement.promise;
        return DOCUMENT_PAGE_SIZES;
    });
    const service = createRenderingScenarioOwner(deps);
    const owner = sender();
    const documentRequest = {
        ownerId: request.ownerId,
        documentRevision: request.documentRevision,
        sourcePdfPath: request.sourcePdfPath,
    };

    const pending = previewOf(service, owner, {
        ...request,
        visible: true,
    });
    await measuring.promise;
    // The caller goes away; the shared measurement does not, because it is
    // the document's work rather than this request's.
    service.cancel(owner, {
        ...documentRequest,
        invalidateRawCache: false,
        retainPages: [],
    });
    await expect(pending).rejects.toMatchObject({name: 'AbortError'});
    expect(measurementSignal?.aborted).toBe(false);

    // Closing the document is what stops it, for everyone at once, without
    // any one caller having had to own the cancellation.
    service.cancel(owner, documentRequest);
    expect(measurementSignal?.aborted).toBe(true);
    releaseMeasurement.resolve(undefined);
}

export async function scenarioCarriesAPageTheEngineFittedBelowTheDocumentScaleAcrossTheBridge(): Promise<void> {
    const {deps} = await previewDependencies();
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {pages: Array<{outputs: Array<{metadataPath: string}>}>};
        const output = manifest.pages[0]!.outputs[0]!;
        const metadata = JSON.parse(await readFile(output.metadataPath, 'utf8')) as Record<string, unknown>;
        await writeFile(
            output.metadataPath,
            JSON.stringify({
                ...metadata,
                outputWidthPx: 252,
                outputHeightPx: 232,
                canvasWidthPx: 200,
                canvasHeightPx: 180,
                canvasPolicy: 'strict-maximum',
                canvasOverflow: true,
                matchedCanvasTargetWidthPx: 200,
                matchedCanvasTargetHeightPx: 180,
                matchedCanvasTargetWidthPoints: 96,
                matchedCanvasTargetHeightPoints: 86.4,
                matchedCanvasContentWidthPx: 196,
                matchedCanvasContentHeightPx: 180,
                placementOffsetXPx: 2,
                placementOffsetYPx: 0,
                warnings: [],
                warningEvents: [
                    {
                        code: 'matched-canvas-content-fitted',
                        unit: 'px',
                        contentWidth: 196,
                        contentHeight: 180,
                        innerWidth: 196,
                        innerHeight: 180,
                        documentCanvasWidth: 200,
                        documentCanvasHeight: 180,
                    },
                ],
            }),
        );
    });

    const result = await previewOf(createRenderingScenarioOwner(deps), sender(), request);

    // The page arrives whole, with the native sentence.
    expect(result).toMatchObject({
        outputs: [
            {
                metadata: {
                    outputWidthPx: 252,
                    outputHeightPx: 232,
                    canvasWidthPx: 200,
                    canvasHeightPx: 180,
                    matchedCanvasContentWidthPx: 196,
                    matchedCanvasContentHeightPx: 180,
                    placementOffsetXPx: 2,
                    canvasOverflow: true,
                    warnings: [
                        formatScanCleanupWarningEvent({
                            code: 'matched-canvas-content-fitted',
                            unit: 'px',
                            contentWidth: 196,
                            contentHeight: 180,
                            innerWidth: 196,
                            innerHeight: 180,
                            documentCanvasWidth: 200,
                            documentCanvasHeight: 180,
                        }),
                    ],
                },
            },
        ],
    });
}

export async function scenarioAnswersTheVisiblePageWhenThePrefetchThatStartedTheMeasurementIsDropped(): Promise<void> {
    const {deps} = await previewDependencies();
    const measuring = Promise.withResolvers<undefined>();
    const releaseMeasurement = Promise.withResolvers<undefined>();
    let measurements = 0;
    // The real reader passes its caller's signal to the native command, so
    // a measurement that carries one dies with that caller.
    deps.getPageSizes = vi.fn(async (_path, options) => {
        measurements += 1;
        measuring.resolve(undefined);
        if (options?.signal) {
            await waitForRelease(releaseMeasurement.promise, options.signal);
        } else {
            await releaseMeasurement.promise;
        }
        return DOCUMENT_PAGE_SIZES;
    });
    const canvases = new Map<number, unknown>();
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            documentCanvas?: unknown;
            pages: Array<{sourcePageIndex: number}>;
        };
        canvases.set(manifest.pages[0]!.sourcePageIndex + 1, manifest.documentCanvas);
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });
    const service = createRenderingScenarioOwner(deps);
    const owner = sender();

    const prefetch = previewOf(service, owner, {
        ...request,
        pageNumber: requirePageNumber(2),
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
    });
    await measuring.promise;
    const visible = previewOf(service, owner, {
        ...request,
        visible: true,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
    });
    // The prefetch that started the measurement is retired while the page
    // the user is on is still waiting for it.
    service.cancel(owner, {
        ownerId: request.ownerId,
        documentRevision: request.documentRevision,
        sourcePdfPath: request.sourcePdfPath,
        invalidateRawCache: false,
        retainPages: [1],
    });
    releaseMeasurement.resolve(undefined);

    await expect(prefetch).rejects.toMatchObject({name: 'AbortError'});
    await expect(visible).resolves.toMatchObject({pageNumber: 1});
    // And it got the measured canvas, not the empty answer a cancelled
    // measurement would have left behind.
    expect(canvases.get(1)).toEqual(DOCUMENT_CANVAS);
    expect(measurements).toBe(1);
}

export async function scenarioKeepsTheSharedMeasurementAliveWhenALaterAwaiterIsCancelled(): Promise<void> {
    const {deps} = await previewDependencies();
    const measuring = Promise.withResolvers<undefined>();
    const releaseMeasurement = Promise.withResolvers<undefined>();
    let measurements = 0;
    // The real reader passes its caller's signal to the native command, so
    // a measurement that carries one dies with that caller.
    deps.getPageSizes = vi.fn(async (_path, options) => {
        measurements += 1;
        measuring.resolve(undefined);
        if (options?.signal) {
            await waitForRelease(releaseMeasurement.promise, options.signal);
        } else {
            await releaseMeasurement.promise;
        }
        return DOCUMENT_PAGE_SIZES;
    });
    const canvases = new Map<number, unknown>();
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as {
            documentCanvas?: unknown;
            pages: Array<{sourcePageIndex: number}>;
        };
        canvases.set(manifest.pages[0]!.sourcePageIndex + 1, manifest.documentCanvas);
        await originalSidecar(binary, manifestPath, signal, log, onProgress);
    });
    const service = createRenderingScenarioOwner(deps);
    const owner = sender();

    const visible = previewOf(service, owner, {
        ...request,
        visible: true,
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
    });
    await measuring.promise;
    const neighbour = previewOf(service, owner, {
        ...request,
        pageNumber: requirePageNumber(2),
        layoutByPage: SETTLED_SINGLE_LAYOUT_BY_PAGE,
    });
    service.cancel(owner, {
        ownerId: request.ownerId,
        documentRevision: request.documentRevision,
        sourcePdfPath: request.sourcePdfPath,
        invalidateRawCache: false,
        retainPages: [1],
    });
    releaseMeasurement.resolve(undefined);

    await expect(neighbour).rejects.toMatchObject({name: 'AbortError'});
    await expect(visible).resolves.toMatchObject({pageNumber: 1});
    expect(canvases.get(1)).toEqual(DOCUMENT_CANVAS);
    expect(measurements).toBe(1);
}

export async function scenarioPublishesAReRenderedRasterOverADestinationAnotherRequestStillHolds(): Promise<void> {
    const {deps} = await previewDependencies();
    const published: Array<[string, string]> = [];
    deps.publishRaster = vi.fn(async (source: string, destination: string, options) => {
        published.push([source, destination]);
        await atomicReplace(source, destination, options);
    });
    const service = createRenderingScenarioOwner(deps);
    const owner = sender();

    await previewOf(service, owner, request);
    service.cancel(owner, {
        ownerId: request.ownerId,
        documentRevision: request.documentRevision,
        sourcePdfPath: request.sourcePdfPath,
    });
    await previewOf(service, owner, request);

    // Every publication is a replace of the page's stable path rather than
    // a raw rename, so a destination another request has open is moved
    // aside instead of failing the write on Windows.
    expect(published.length).toBeGreaterThanOrEqual(2);
    expect(published.every(([source, destination]) => source.includes('.part.png') && !destination.includes('.part.'))).toBe(true);
    expect(vi.mocked(deps.publishRaster).mock.calls.every((call) => call[2]?.durable === false)).toBe(true);
}
describe('scanCleanupPreviewRenderingTest', () => {
    it('uses the rendering owner boundary for job disposal', async () => {
        const retention = scanCleanupRasterRetention(defaultDependencies);
        const owner = scanCleanupPreviewRenderingOwner(defaultDependencies, retention);
        expect(owner).toHaveProperty('preview');
        await expect(owner.dispose()).resolves.toBeUndefined();
        await retention.dispose();
    });
    const scenarios = [
        ['return real sidecar bytes and metadata', scenarioReturnsRealSidecarBytesAndValidatedMetadata],
        ['avoid upscaling a proven 72-DPI document', scenarioDoesNotUpscaleAProven72DPIRasterDocumentForItsBasePreview],
        ['bound an oversized raster before Poppler', scenarioBoundsAPhysicallyOversizedScanPreviewBeforePopplerRasterizesIt],
        ['stream display raster and clean source-grid text', scenarioStreamsTheDisplayRasterButCleansBinaryPreviewTextOnTheSourceGrid],
        ['render a bounded detail region', scenarioRendersOnlyTheRequestedZoomRegionAtTrueOutputDPIWithinTheTileBudget],
        ['handoff detail through shared raster retention', scenarioHandsTheDetailTileToTheSidecarThroughTheSharedRasterHandoff],
        ['retain recent base analysis while pruning stale entries', scenarioKeepsARecentlyReadBaseAnalysisWhilePruningAStaleEntry],
        ['probe only the requested page first', scenarioProbesOnlyTheRequestedPageForTheFirstPreviewRasterStructure],
        ['keep intrinsic canvases without geometry', scenarioKeepsIntrinsicPageCanvasesWhenTheDocumentGeometryCannotBeRead],
        [
            'present classified spreads on half-sheet canvas',
            scenarioPresentsAClassifiedSpreadOnAHalfSheetCanvasWithoutForcingAnUnmeasuredCut,
        ],
        ['reuse detected output mode', scenarioReusesTheDetectedOutputModeForAnAutomaticPreview],
        ['stop canceled trusted extraction', scenarioDoesNotTurnACanceledTrustedLayerExtractionIntoARasterFallback],
        ['reuse base geometry for detail', scenarioReusesBaseGeometryForDetailAfterDetectionResolvesAuto],
        ['render matched lossless page with fallback', scenarioRendersAMatchedLosslessPageTheFinalRunCannotKeepLossless],
        ['keep matched lossless page lossless', scenarioKeepsAMatchedLosslessPageLosslessWhenTheDocumentSharesOneGrid],
        ['publish matched-size review with lossless base', scenarioPublishesTheMatchedSizeReviewWithALosslessBasePreview],
        ['use analysis-only lossless metadata', scenarioUsesAnalysisOnlyOutputMetadataForTheLosslessOriginalPagePreview],
        ['match provisional known-page previews', scenarioMatchesProvisionalPreviewsFromKnownPagesWithoutGuessingUnknownLayouts],
        ['keep separate crops without matching', scenarioLeavesEveryPageItsOwnCropWhenPageSizesAreNotMatched],
        ['retry measurement after fallback', scenarioPreviewsWithoutMatchingWhenItCannotMeasureAndMeasuresAgainNextTime],
        ['measure under the document owner', scenarioMeasuresUnderTheDocumentRatherThanUnderTheRequestThatAskedFirst],
        ['carry engine fit across the bridge', scenarioCarriesAPageTheEngineFittedBelowTheDocumentScaleAcrossTheBridge],
        ['answer visible page after prefetch drop', scenarioAnswersTheVisiblePageWhenThePrefetchThatStartedTheMeasurementIsDropped],
        ['keep shared measurement for another awaiter', scenarioKeepsTheSharedMeasurementAliveWhenALaterAwaiterIsCancelled],
        ['publish over a held destination safely', scenarioPublishesAReRenderedRasterOverADestinationAnotherRequestStillHolds],
    ] as const;
    it.each(scenarios)('%s', async (_name, scenario) => {
        await scenario();
    });
});

it('declines a conflicting prefetch while the visible page renders once', async () => {
    const {deps, service} = await previewFixture();
    const rendering = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    const runSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifest, signal, log, onProgress) => {
        rendering.resolve();
        await waitForRelease(release.promise, signal);
        return runSidecar(binary, manifest, signal, log, onProgress);
    });
    const owner = sender();
    try {
        const visible = service.preview(owner, {
            ...request,
            visible: true,
        });
        await rendering.promise;
        const prefetch = service.preview(owner, {
            ...request,
            requestId: requireRequestId('prefetch-other-inputs'),
            options: {
                ...request.options,
                thickness: 1,
            },
        });
        release.resolve();

        await expect(prefetch).resolves.toEqual({canceled: true});
        await expect(visible).resolves.toMatchObject({
            pageNumber: 1,
            requestId: request.requestId,
            outputs: [expect.objectContaining({imageData: PNG})],
        });
        expect(deps.runSidecar).toHaveBeenCalledOnce();
    } finally {
        release.resolve();
        await service.dispose();
    }
});

describe('scan cleanup preview identity', () => {
    const pageOverride = (rotationDegrees: 0 | 90) => ({
        rotationDegrees,
        layoutOverride: 'auto' as const,
        excluded: false,
        manualSplit: null,
    });
    const withSecondPage = (matchPageSize: boolean, rotationDegrees: 0 | 90) => ({
        ...request,
        options: {
            ...request.options,
            matchPageSize,
            pageOverrides: {'2': pageOverride(rotationDegrees)},
        },
    });

    it("ignores another page's exception when the page size is not matched", () => {
        expect(previewIdentityKey(withSecondPage(false, 0))).toBe(previewIdentityKey(withSecondPage(false, 90)));
    });

    it("keeps every page's exception when the matched canvas depends on it", () => {
        expect(previewIdentityKey(withSecondPage(true, 0))).not.toBe(previewIdentityKey(withSecondPage(true, 90)));
    });
});

describe('base analysis cache budget', () => {
    it('evicts by retained mask and metadata payload, not only raster bytes', () => {
        const cache = new Map<string, IBasePreviewAnalysis>();
        const canonicalRasterBytes = 2 * 1024 * 1024 - 10 * 1024;
        const outputs = {full: {maskPng: 'x'.repeat(90 * 1024)}};
        for (let index = 0; index < 32; index++) {
            cache.set(
                String(index),
                cast<IBasePreviewAnalysis>({
                    id: String(index),
                    pins: 0,
                    retainedBytes: canonicalRasterBytes + Buffer.byteLength(JSON.stringify(outputs)),
                    outputs,
                    analysisDirectory: `unused-${String(index)}`,
                }),
            );
        }
        pruneBaseAnalysisCache(cache, () => undefined);
        const retainedBytes = [...cache.values()].reduce((total, analysis) => total + analysis.retainedBytes, 0);
        expect(retainedBytes).toBeLessThanOrEqual(BASE_ANALYSIS_CACHE_BYTE_LIMIT);
        expect(cache.size).toBeLessThan(32);
    });

    it('never evicts an analysis a running detail pins, and removes each evicted one once', () => {
        const cache = new Map<string, IBasePreviewAnalysis>();
        for (let index = 0; index < 34; index++) {
            cache.set(String(index), cast<IBasePreviewAnalysis>({id: String(index), pins: index === 0 ? 1 : 0, retainedBytes: 1}));
        }
        const removed: string[] = [];
        pruneBaseAnalysisCache(cache, (analysis) => removed.push(analysis.id));
        expect(removed).toEqual(['1', '2']);
        expect(cache.has('0')).toBe(true);
        expect(cache.size).toBe(32);
    });
});

/** Base outputs measure 1000x1500 px, so a zoomed viewport plans a real detail tile. */
function useDetailTileSidecar(
    deps: IScanCleanupPreviewDependencies,
    onDetail: (plan: NonNullable<TDetailPreviewManifest['pages'][number]['detailRenderPlan']>) => Promise<void> = async () => undefined,
) {
    deps.detectSourceDpi = vi.fn(async () => 300);
    deps.renderPage = vi.fn(async (_paths, _log, _page, _source, outputPath, dpi, _environment, _signal, crop) => {
        await writeFile(
            outputPath,
            pngWithDimensions(crop?.width ?? Math.round((1_000 * dpi) / 150), crop?.height ?? Math.round((1_500 * dpi) / 150)),
        );
    });
    const originalSidecar = deps.runSidecar;
    deps.runSidecar = vi.fn(async (binary, manifestPath, signal, log, onProgress, options) => {
        const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as TDetailPreviewManifest;
        const page = manifest.pages[0]!;
        if (page.detailRenderPlan !== undefined) {
            await onDetail(page.detailRenderPlan);
        }
        await originalSidecar(binary, manifestPath, signal, log, onProgress, options);
        const output = page.outputs[0]!;
        const metadata = JSON.parse(await readFile(output.metadataPath, 'utf8')) as Record<string, unknown>;
        const region = page.detailRenderPlan?.renderRegion;
        const full = {xPx: 0, yPx: 0, widthPx: 1_000, heightPx: 1_500};
        await writeFile(output.outputPath, pngWithDimensions(region?.widthPx ?? 1_000, region?.heightPx ?? 1_500));
        await writeFile(
            output.metadataPath,
            JSON.stringify({
                ...metadata,
                ...(region === undefined
                    ? {sourceRegion: full, contentBox: full, inputWidthPx: 1_000, inputHeightPx: 1_500}
                    : {sourceDpi: 300, renderDpi: 300, requestedRenderDpi: 300, renderRegion: region}),
                outputWidthPx: region === undefined ? 1_000 : 4_000,
                outputHeightPx: region === undefined ? 1_500 : 6_000,
                canvasWidthPx: region === undefined ? 1_000 : 4_000,
                canvasHeightPx: region === undefined ? 1_500 : 6_000,
            }),
        );
    });
}

const zoomedViewports = {
    full: {xNormalized: 0.25, yNormalized: 0.2, widthNormalized: 0.5, heightNormalized: 0.45, rotationDegrees: 0 as const},
};

describe('detail preview base handle', () => {
    it('refines its base after the detection store changed the page plan', async () => {
        const {deps} = await previewDependencies();
        useDetailTileSidecar(deps);
        let detectionProgressed = false;
        // The detection store moves on between the base and its detail: a
        // detail rebuilt from it would name a picture nobody rendered.
        const resolvePreviewRequest = vi.fn(async (_sender: unknown, preview: IScanCleanupPreviewRequest) =>
            detectionProgressed ? {...preview, documentPrior, layoutDetectionComplete: true} : preview,
        );
        const retention = scanCleanupRasterRetention(deps);
        const service = scanCleanupPreviewRenderingOwner(deps, retention, resolvePreviewRequest);
        const previewSender = sender();
        try {
            const base = await previewOf(service, previewSender, request);
            detectionProgressed = true;
            const detail = await previewOf(service, previewSender, {
                ...request,
                requestId: requireRequestId('detail-after-detection'),
                detail: {basePreviewId: base.basePreviewId!, viewports: zoomedViewports, outputMode: 'bw'},
            });
            expect(detail.outputs).toHaveLength(1);
            expect(detail.outputs[0]?.metadata.renderRegion).toBeDefined();
            expect(detail).not.toHaveProperty('basePreviewId');
            expect(resolvePreviewRequest).toHaveBeenCalledOnce();
        } finally {
            await service.dispose();
            await retention.dispose();
        }
    });

    it('keeps the base a running detail reads while newer bases overflow the cache, then evicts it', async () => {
        const {deps} = await previewDependencies();
        deps.getPageCount = vi.fn(async () => 40);
        const detailEntered = Promise.withResolvers<undefined>();
        const releaseDetail = Promise.withResolvers<undefined>();
        let baseCleanedRasterPath: string | undefined;
        useDetailTileSidecar(deps, async (plan) => {
            baseCleanedRasterPath = plan.baseCleanedRasterPath;
            detailEntered.resolve(undefined);
            await releaseDetail.promise;
        });
        const service = createRenderingScenarioOwner(deps);
        const previewSender = sender();
        const pageRequest = (pageNumber: number) => ({
            ...request,
            options: {...request.options, matchPageSize: false},
            pageNumber: requirePageNumber(pageNumber),
            requestId: requireRequestId(`base-${String(pageNumber)}`),
        });
        const detailOf = (basePreviewId: string, requestId: string): IScanCleanupPreviewRequest => ({
            ...pageRequest(1),
            requestId: requireRequestId(requestId),
            detail: {basePreviewId, viewports: zoomedViewports, outputMode: 'bw'},
        });
        try {
            const {basePreviewId} = await previewOf(service, previewSender, pageRequest(1));
            const detail = previewOf(service, previewSender, detailOf(basePreviewId!, 'pinned-detail'));
            await detailEntered.promise;
            for (let pageNumber = 2; pageNumber <= 34; pageNumber += 1) {
                await previewOf(service, previewSender, pageRequest(pageNumber));
            }
            await expect(stat(baseCleanedRasterPath!)).resolves.toBeDefined();
            releaseDetail.resolve(undefined);
            await expect(detail).resolves.toMatchObject({pageNumber: 1});
            // Unpinned, it is the oldest analysis the next base evicts.
            await previewOf(service, previewSender, pageRequest(35));
            await vi.waitFor(() => expect(stat(baseCleanedRasterPath!)).rejects.toMatchObject({code: 'ENOENT'}));
            await expect(service.preview(previewSender, detailOf(basePreviewId!, 'evicted-detail'))).resolves.toEqual({
                canceled: true,
                staleBase: true,
            });
        } finally {
            releaseDetail.resolve(undefined);
            await service.dispose();
        }
    });

    it('answers an A4 300-DPI mixed fallback detail from its base without a sidecar run', async () => {
        const {deps} = await previewDependencies();
        deps.detectSourceDpi = vi.fn(async () => 300);
        // A4 at 150 DPI is 1240x1754 px; the mixed base cleans it at 300 DPI.
        const a4At = (dpi: number) => [Math.round((1_240 * dpi) / 150), Math.round((1_754 * dpi) / 150)] as const;
        deps.renderPage = vi.fn(async (_paths, _log, _page, _source, outputPath, dpi) => {
            await writeFile(outputPath, pngWithDimensions(...a4At(dpi)));
        });
        deps.renderPagePpm = vi.fn(async (_paths, _log, _page, _source, outputPath, dpi) => {
            await writeFile(outputPath, ppmWithDimensions(...a4At(dpi)));
        });
        const service = createRenderingScenarioOwner(deps);
        const previewSender = sender();
        const mixedRequest = {...request, options: {...request.options, outputMode: 'mixed' as const, matchPageSize: false}};
        try {
            const base = await previewOf(service, previewSender, mixedRequest);
            const sidecarRuns = vi.mocked(deps.runSidecar).mock.calls.length;
            const detail = await previewOf(service, previewSender, {
                ...mixedRequest,
                requestId: requireRequestId('mixed-fallback-detail'),
                detail: {basePreviewId: base.basePreviewId!, viewports: zoomedViewports, outputMode: 'mixed'},
            });
            expect(detail.outputs).toEqual([]);
            expect(detail.pageMetadata).toEqual(base.pageMetadata);
            expect(deps.runSidecar).toHaveBeenCalledTimes(sidecarRuns);
        } finally {
            await service.dispose();
        }
    });
});
