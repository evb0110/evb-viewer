import {describe, it, expect, afterEach, vi} from 'vitest';
import {defaultDependencies} from '@electron/features/scan-cleanup/scanCleanupPreviewLifecycle';
import {scanCleanupRasterRetention} from '@electron/features/scan-cleanup/scanCleanupRasterRetention';
import {
    scanCleanupPreviewRenderingOwner,
    type IScanCleanupPreviewRenderingOwner,
} from '@electron/features/scan-cleanup/scanCleanupPreviewRenderingOwner';
import {readFile, readdir, rm} from 'fs/promises';
import {join} from 'path';
import {SCAN_CLEANUP_ERROR_ENVELOPE_SCHEMA} from '@contracts/scan-cleanup/ipc';
import {findSerializableErrorEnvelope} from '@contracts/serializableError';
import {formatScanCleanupErrorByCode} from '@app/modules/scan-cleanup/runtime/formatScanCleanupErrorMessage';
import EN_MESSAGES from '@i18n-app/messages/en';
import type {TTranslateFn} from '@i18n-app';
import {requirePageNumber} from '@contracts/pageNumbers';
import {atomicReplace} from '@electron/utils/atomicReplace';
import {
    BASE_ANALYSIS_CACHE_BYTE_LIMIT,
    previewIdentityKey,
    type IBasePreviewAnalysis,
    type IScanCleanupPreviewDependencies,
} from '@electron/features/scan-cleanup/scanCleanupPreviewShared';
import {pruneBaseAnalysisCache} from '@electron/features/scan-cleanup/scanCleanupPreviewRenderingPipeline';
import {
    createScanCleanupPreviewTestContext,
    createScanCleanupPageRasterSource,
    documentPrior,
    previewOf,
    request,
    SETTLED_SINGLE_LAYOUT_BY_PAGE,
    sender,
} from '@tests/unit/electron/scanCleanupPreviewHarness';
import {cast} from '@tests/helpers/cast';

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
    const scenarios = [
        ['return real sidecar bytes and metadata', scenarioReturnsRealSidecarBytesAndValidatedMetadata],
        ['keep matched lossless page lossless', scenarioKeepsAMatchedLosslessPageLosslessWhenTheDocumentSharesOneGrid],
        ['publish over a held destination safely', scenarioPublishesAReRenderedRasterOverADestinationAnotherRequestStillHolds],
    ] as const;
    it.each(scenarios)('%s', async (_name, scenario) => {
        await scenario();
    });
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
