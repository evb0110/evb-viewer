import {randomUUID} from 'crypto';
import {isAbsolute, join} from 'path';
import {
    buildScanCleanupPdfPageGeometry,
    scaleScanCleanupSourceDpiForUserUnit,
    type IPdfMrcLayers,
    type IDetectedPageRaster,
    type IScanCleanupPageRasterSource,
} from '@evb/scan-cleanup/core/types';
import type {
    IScanCleanupPreviewMetadata,
    IScanCleanupRawPreviewEvent,
    IScanCleanupPreviewRequest,
    IScanCleanupPreviewResult,
    TScanCleanupPreviewWireResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {IPdfPageSize, IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {createPdfJobDecryptScope} from '@electron/pdf/sourceDpiDetection';
import {
    PREVIEW_DPI,
    resolvePagePreviewDpi,
    resolvePreviewProcessingDpi,
    resolvePreviewRasterPlan,
    resolveScanCleanupAnalysisDpi,
} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {attachScanCleanupPageOverrideDefaults, getScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {resolveScanCleanupEffectiveOutputMode} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    decodeNativeScanCleanupPreviewOutputMetadataJson,
    decodeNativeScanCleanupPreviewPageMetadataJson,
} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import {
    DEFAULT_SOURCE_DPI,
    isBasePreviewEnlargedForDetail,
    isBasePreviewOutputEnlarged,
    projectScanCleanupLosslessPreview,
    projectScanCleanupPreviewOutputMetadata,
    projectScanCleanupPreviewPageMetadata,
    resolveFallbackDetailDpi,
} from '@evb/scan-cleanup/core/policy/scanCleanupPreviewPolicy';
import {resolveReusablePagePlan} from '@evb/scan-cleanup/core/policy/effectiveOptions';
import {buildRunnableNativeScanCleanupManifest} from '@evb/scan-cleanup/core/policy/buildRunnableNativeScanCleanupManifest';
import {
    resolveScanCleanupDocumentCanvasDpi,
    resolveScanCleanupDocumentCanvasFromAccumulator,
    resolveScanCleanupMatchedSizeReviewFromAccumulator,
    resolveScanCleanupProvisionalDocumentCanvasFromAccumulator,
} from '@evb/scan-cleanup/core/policy/documentCanvas';
import {createScanCleanupMatchedSizeSignature} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import {
    resolveSourceMrcLayerRejection,
    resolveSourceMrcReuseRejection,
    shouldExtractTrustedMrcForeground,
} from '@evb/scan-cleanup/core/policy/scanCleanupRepresentationPolicy';

import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {createLogger} from '@electron/utils/createLogger';
import type {TScanCleanupWarningEvent} from '@contracts/scan-cleanup/nativeProtocolV3';
import type {
    IBasePreviewAnalysis,
    IBoundedPreviewGeometry,
    IScanCleanupRenderingDependencies,
    IScanCleanupRenderingRetention,
} from '@electron/features/scan-cleanup/scanCleanupPreviewShared';
import {hasBoundedMatchedRasterResample, isScanCleanupSignalAborted} from '@electron/features/scan-cleanup/scanCleanupPreviewShared';
import {readBoundedPreviewGeometry} from '@electron/features/scan-cleanup/scanCleanupRasterMeasurement';
import {
    persistBaseAnalysisArtifacts,
    pruneBaseAnalysisCache,
    runDetailPreview,
} from '@electron/features/scan-cleanup/scanCleanupPreviewRenderingPipeline';
import {logScanCleanupMessage, readPreviewBytes} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionIo';
const logger = createLogger('scan-cleanup-preview-renderer');

const STALE_BASE = {canceled: true, staleBase: true} as const;

/**
 * A base request renders and retains its analysis under a new id. A detail
 * request names that id and replays the base's frozen request and canvas, so
 * detection progress since the base cannot change what it refines.
 */
export async function scanCleanupPreviewRenderer(
    incoming: IScanCleanupPreviewRequest,
    signal: AbortSignal,
    retention: IScanCleanupRenderingRetention,
    baseAnalysisCache: Map<string, IBasePreviewAnalysis>,
    dependencies: IScanCleanupRenderingDependencies,
    emitRawRaster: (raw: IScanCleanupRawPreviewEvent) => void,
    managedScratchPath: string | undefined,
    scheduleBaseAnalysisRemoval: (analysis: IBasePreviewAnalysis) => void,
    claimId?: string,
    rasterMaxPixels?: number,
): Promise<TScanCleanupPreviewWireResult> {
    const fileSystem = dependencies.fileSystem;
    if (!fileSystem) {
        throw new Error('Scan cleanup preview requires injected filesystem capabilities');
    }
    if (!isAbsolute(incoming.sourcePdfPath)) {
        throw new Error('Scan cleanup preview requires an absolute source path');
    }
    if (signal.aborted) {
        throw signal.reason;
    }
    if (!dependencies.readFile) {
        throw new Error('Scan cleanup preview rendering requires an injected readFile capability');
    }
    let base: IBasePreviewAnalysis | undefined;
    let request = incoming;
    if (incoming.detail !== undefined) {
        base = baseAnalysisCache.get(incoming.detail.basePreviewId);
        if (
            base === undefined ||
            base.request.sourcePdfPath !== incoming.sourcePdfPath ||
            base.request.documentRevision !== incoming.documentRevision ||
            base.request.pageNumber !== incoming.pageNumber ||
            (incoming.detail.outputMode !== 'mixed' && base.outputMode !== incoming.detail.outputMode)
        ) {
            return STALE_BASE;
        }
        baseAnalysisCache.delete(base.id);
        baseAnalysisCache.set(base.id, base);
        request = {...base.request, requestId: incoming.requestId, detail: incoming.detail};
    }
    attachScanCleanupPageOverrideDefaults(request.options.pageOverrides, request.options.pageOverrideDefaults, request.options.marginsMm);
    const document = await retention.openDocument(request, claimId);
    const scratch =
        managedScratchPath ??
        (await fileSystem.mkdtemp(join(dependencies.getTempDir(), 'scan-cleanup-preview-')).catch(async (error: unknown) => {
            await retention.release(document, claimId);
            throw error;
        }));
    let pinned: IBasePreviewAnalysis | null = null;
    let unprovenTermination = false;
    const previewPageOpsBinary = dependencies.resolvePageOpsBinary();
    const previewDecryptScope = createPdfJobDecryptScope({
        sourcePath: document.sourcePdfPath,
        scratchRoot: scratch,
        ownerId: `scan-cleanup-preview:${request.requestId}`,
        ...(previewPageOpsBinary === null ? {} : {pageOpsBinaryPath: previewPageOpsBinary}),
        log: logScanCleanupMessage,
    });
    const claimedRasterPages = new Map<string, [number, number]>();
    // Every raster this preview renders shares its page view, so the view is
    // kept once beside the claims it qualifies.
    let claimedRasterView: 'mediabox' | undefined;
    const rememberRasterClaim = (pageNumber: number, dpi: number) => {
        if (claimId !== undefined) {
            claimedRasterPages.set(`${String(pageNumber)}\u0000${String(dpi)}`, [pageNumber, dpi]);
        }
    };
    try {
        if (base !== undefined) {
            // Evicted while the document opened or raster paint policy changed: its artifacts are stale.
            if (
                baseAnalysisCache.get(base.id) !== base ||
                base.sourceStatIdentity !== document.sourceStatIdentity ||
                base.rasterRecipeDigest !== document.rasterRecipeDigest
            ) {
                return STALE_BASE;
            }
            base.pins += 1;
            pinned = base;
        }
        const previewWarningEvents: TScanCleanupWarningEvent[] = [];
        const totalPages = await retention.pageCount(document, signal);
        let pageSizeStore: IPdfPageSizeStore | null = null;
        let pageSize: IPdfPageSize | undefined;
        let boundedGeometry: IBoundedPreviewGeometry | null = null;
        let previewRasterPlan = resolvePreviewRasterPlan(null, new Map<number, number>());
        try {
            pageSizeStore = await retention.pageSizeStore(document, signal);
            boundedGeometry = await readBoundedPreviewGeometry(document, pageSizeStore, totalPages, request, signal);
            // A page whose plan detection measured on its wider MediaBox view is
            // previewed through that view, as cleanup renders it; replaying the
            // normalized plan onto the narrower CropBox raster would cut the
            // wrong content.
            pageSize =
                request.sourcePageMetadata?.renderBox === 'mediabox' && boundedGeometry.pageSize !== undefined
                    ? {
                          ...boundedGeometry.pageSize,
                          xPoints: request.sourcePageMetadata.xPoints,
                          yPoints: request.sourcePageMetadata.yPoints,
                          widthPoints: request.sourcePageMetadata.widthPoints,
                          heightPoints: request.sourcePageMetadata.heightPoints,
                          renderBox: 'mediabox',
                      }
                    : boundedGeometry.pageSize;
            claimedRasterView = pageSize?.renderBox === 'mediabox' ? 'mediabox' : undefined;
            const pageDpiByNumber = new Map<number, number>();
            if (boundedGeometry.pageSourceDpi !== undefined) {
                pageDpiByNumber.set(request.pageNumber, boundedGeometry.pageSourceDpi);
            }
            const renderDpiByPageNumber = new Map<number, number>();
            if (pageSize !== undefined) {
                renderDpiByPageNumber.set(
                    request.pageNumber,
                    resolvePagePreviewDpi(pageSize, Math.min(PREVIEW_DPI, boundedGeometry.pageSourceDpi ?? boundedGeometry.previewDpi)),
                );
            }
            previewRasterPlan = {
                dpi: boundedGeometry.previewDpi,
                pageDpiByNumber,
                renderDpiByPageNumber,
            };
        } catch (error) {
            if (getUnprovenNativeTerminationDetail(error) !== undefined || isScanCleanupSignalAborted(signal)) {
                throw error;
            }
            if (request.options.matchPageSize) {
                const detail = getErrorMessage(error);
                previewWarningEvents.push({
                    code: 'matched-canvas-geometry-unmeasured',
                    detail,
                });
                logger.warn('Scan cleanup preview dropped matched page size', {detail});
            } else {
                logger.debug('Scan cleanup preview kept the 150-DPI geometry fallback', {error: getErrorMessage(error)});
            }
        }
        let boundedRasterSource: IScanCleanupPageRasterSource | null = null;
        let boundedRasterPage: IDetectedPageRaster | undefined;
        let boundedRasterizedByMatching = false;
        if (pageSizeStore !== null) {
            boundedRasterSource = await retention.rasterPageSource(document, signal, undefined, previewDecryptScope);
            if (!request.options.matchPageSize) {
                boundedRasterPage = await boundedRasterSource.getPageRaster(request.pageNumber);
            }
        }
        const resolveSourceDpiCandidate = async () => {
            if (boundedRasterPage !== undefined) {
                return boundedRasterPage.dpi;
            }
            if (boundedRasterSource?.detected === true) {
                return null;
            }
            const detected = await retention.sourceDpi(document, request.pageNumber, signal, undefined, previewDecryptScope);
            return detected === null ? null : scaleScanCleanupSourceDpiForUserUnit(detected, pageSize?.userUnit);
        };
        let sourceDpiCandidate: number | null | undefined;
        if (!request.options.matchPageSize) {
            sourceDpiCandidate = await resolveSourceDpiCandidate();
            if (
                sourceDpiCandidate !== null &&
                sourceDpiCandidate !== undefined &&
                Number.isFinite(sourceDpiCandidate) &&
                sourceDpiCandidate > 0
            ) {
                const dpi = Math.min(PREVIEW_DPI, sourceDpiCandidate);
                const renderDpi = pageSize === undefined ? dpi : resolvePagePreviewDpi(pageSize, dpi);
                previewRasterPlan = {
                    dpi,
                    pageDpiByNumber: new Map([[request.pageNumber, sourceDpiCandidate]]),
                    renderDpiByPageNumber: new Map([[request.pageNumber, renderDpi]]),
                };
            }
        }
        const documentCanvas = base
            ? base.documentCanvas
            : request.options.matchPageSize && boundedGeometry !== null
              ? resolveScanCleanupProvisionalDocumentCanvasFromAccumulator(
                    boundedGeometry.accumulator,
                    previewRasterPlan.dpi,
                    request.options,
                    request.layoutDetectionComplete === true,
                    rasterMaxPixels,
                )
              : null;
        // A base preview replans the matched canvas under the current request,
        // so it is the one preview that may publish what causes that size; a
        // detail tile replays its frozen base and publishes nothing.
        const matchedSizeReview =
            base === undefined && request.detail === undefined && request.options.matchPageSize && boundedGeometry !== null
                ? resolveScanCleanupMatchedSizeReviewFromAccumulator({
                      accumulator: boundedGeometry.accumulator,
                      renderDpi: previewRasterPlan.dpi,
                      options: request.options,
                      layoutEvidenceComplete: request.layoutDetectionComplete === true,
                      provisional: true,
                      identity: {
                          ownerId: request.ownerId,
                          documentRevision: request.documentRevision,
                          matchedSizeSignature: createScanCleanupMatchedSizeSignature(request.options),
                      },
                      ...(rasterMaxPixels === undefined ? {} : {rasterMaxPixels}),
                  })
                : null;
        const matchingCanvas =
            request.options.preserveOriginalQuality === true && request.options.matchPageSize && boundedGeometry !== null
                ? (documentCanvas ??
                  resolveScanCleanupDocumentCanvasFromAccumulator(
                      boundedGeometry.accumulator,
                      previewRasterPlan.dpi,
                      request.options,
                      request.layoutDetectionComplete === true,
                      rasterMaxPixels,
                  ))
                : null;
        if (
            request.options.preserveOriginalQuality === true &&
            request.options.matchPageSize &&
            matchingCanvas !== null &&
            pageSizeStore !== null &&
            boundedRasterSource !== null
        ) {
            boundedRasterizedByMatching = await hasBoundedMatchedRasterResample({
                canvas: matchingCanvas,
                layoutByPage: request.layoutByPage,
                options: request.options,
                pageSizeStore,
                rasterSource: boundedRasterSource,
            });
        }
        if (boundedRasterSource !== null && request.options.matchPageSize) {
            boundedRasterPage = await boundedRasterSource.getPageRaster(request.pageNumber);
        }
        if (request.options.matchPageSize && request.detail !== undefined) {
            sourceDpiCandidate = await resolveSourceDpiCandidate();
        }
        const pagePreviewRenderDpi = previewRasterPlan.renderDpiByPageNumber.get(request.pageNumber) ?? previewRasterPlan.dpi;
        const basePreviewDpi =
            documentCanvas === null
                ? pagePreviewRenderDpi
                : Math.min(pagePreviewRenderDpi, Math.max(1, Math.floor(resolveScanCleanupDocumentCanvasDpi(documentCanvas))));
        const baseRaw = await retention.materializeRawRaster(
            document,
            request.pageNumber,
            signal,
            dependencies,
            totalPages,
            basePreviewDpi,
            pageSize,
            claimId,
        );
        rememberRasterClaim(request.pageNumber, baseRaw.dpi);
        const streamedRaw = request.detail === undefined;
        if (streamedRaw) {
            emitRawRaster({
                ownerId: request.ownerId,
                documentRevision: request.documentRevision,
                requestId: request.requestId,
                pageNumber: request.pageNumber,
                totalPages: baseRaw.totalPages,
                rawImageData: baseRaw.bytes,
                rawWidthPx: baseRaw.width,
                rawHeightPx: baseRaw.height,
            });
        }
        let inputPath = baseRaw.path;
        let renderDpi = basePreviewDpi;
        let requestedRenderDpi = basePreviewDpi;
        let sourceDpi = previewRasterPlan.pageDpiByNumber.get(request.pageNumber) ?? previewRasterPlan.dpi;
        const sourceRasterDetected = boundedRasterPage !== undefined;
        sourceDpi = boundedRasterPage?.dpi ?? sourceDpi;
        const pageOverride = getScanCleanupPageOverride(request.options.pageOverrides, request.pageNumber);
        if (request.detail === undefined) {
            const outputMode = resolveScanCleanupEffectiveOutputMode({
                options: request.options,
                pageOverride,
                detectedOutputMode: request.outputModeRecommendation,
            });
            const requestedPreviewProcessingDpi = resolvePreviewProcessingDpi({
                displayDpi: basePreviewDpi,
                outputMode,
                sourceDpi,
            });
            const processingDocumentCanvas =
                documentCanvas !== null && requestedPreviewProcessingDpi > basePreviewDpi && boundedGeometry !== null
                    ? resolveScanCleanupProvisionalDocumentCanvasFromAccumulator(
                          boundedGeometry.accumulator,
                          requestedPreviewProcessingDpi,
                          request.options,
                          request.layoutDetectionComplete === true,
                          rasterMaxPixels,
                      )
                    : null;
            const previewProcessingDpi =
                processingDocumentCanvas === null
                    ? requestedPreviewProcessingDpi
                    : Math.max(1, Math.floor(resolveScanCleanupDocumentCanvasDpi(processingDocumentCanvas)));
            if (previewProcessingDpi !== basePreviewDpi) {
                ({path: inputPath} = await retention.materializeRawRasterPath(
                    document,
                    request.pageNumber,
                    signal,
                    dependencies,
                    baseRaw.totalPages,
                    previewProcessingDpi,
                    pageSize,
                    claimId,
                ));
                rememberRasterClaim(request.pageNumber, previewProcessingDpi);
                renderDpi = previewProcessingDpi;
                requestedRenderDpi = previewProcessingDpi;
            }
        }
        let fallbackDetail = false;
        if (request.detail && base) {
            const detailRequest = request as IScanCleanupPreviewRequest & {detail: NonNullable<IScanCleanupPreviewRequest['detail']>};
            if (isBasePreviewEnlargedForDetail(detailRequest.detail.viewports, base.outputs, base.baseRenderDpi)) {
                return {
                    pageNumber: request.pageNumber,
                    totalPages: baseRaw.totalPages,
                    rawWidthPx: baseRaw.width,
                    rawHeightPx: baseRaw.height,
                    pageMetadata: base.pageMetadata,
                    outputs: [],
                };
            }
            const hasManualZones = (pageOverride.manualZones?.picture.length ?? 0) > 0 || (pageOverride.manualZones?.fill.length ?? 0) > 0;
            if (request.detail.outputMode !== 'mixed' && !hasManualZones) {
                if (base.baseRenderDpi !== baseRaw.dpi) {
                    ({path: inputPath} = await retention.materializeRawRasterPath(
                        document,
                        request.pageNumber,
                        signal,
                        dependencies,
                        baseRaw.totalPages,
                        base.baseRenderDpi,
                        pageSize,
                        claimId,
                    ));
                    rememberRasterClaim(request.pageNumber, base.baseRenderDpi);
                }
                return await runDetailPreview(
                    detailRequest,
                    signal,
                    baseRaw,
                    inputPath,
                    base,
                    sourceDpiCandidate,
                    sourceRasterDetected,
                    scratch,
                    dependencies,
                    rasterMaxPixels,
                    pageSize?.userUnit,
                    pageSize,
                );
            }
            fallbackDetail = true;
            sourceDpi =
                sourceDpiCandidate !== null &&
                sourceDpiCandidate !== undefined &&
                Number.isFinite(sourceDpiCandidate) &&
                sourceDpiCandidate > 0
                    ? sourceDpiCandidate
                    : DEFAULT_SOURCE_DPI;
            const fallbackDpi = resolveFallbackDetailDpi(
                detailRequest,
                baseRaw,
                sourceDpi,
                sourceRasterDetected,
                documentCanvas,
                base.baseRenderDpi,
            );
            if (fallbackDpi === null) {
                return {
                    pageNumber: request.pageNumber,
                    totalPages: baseRaw.totalPages,
                    rawWidthPx: baseRaw.width,
                    rawHeightPx: baseRaw.height,
                    pageMetadata: base.pageMetadata,
                    outputs: [],
                };
            }
            ({renderDpi, requestedRenderDpi} = fallbackDpi);
            if (renderDpi !== baseRaw.dpi) {
                ({path: inputPath} = await retention.materializeRawRasterPath(
                    document,
                    request.pageNumber,
                    signal,
                    dependencies,
                    baseRaw.totalPages,
                    renderDpi,
                    pageSize,
                    claimId,
                ));
                rememberRasterClaim(request.pageNumber, renderDpi);
            }
        }
        if (isScanCleanupSignalAborted(signal)) {
            throw signal.reason;
        }
        const binary = dependencies.resolveBinary();
        if (!binary) {
            throw new Error('Scan cleanup native tool is unavailable');
        }
        // Detection classified this page on the same plane, so its retained
        // raster is reused here when it is still cached.
        const analysisDpi = resolveScanCleanupAnalysisDpi(pageSize);
        const canonicalRaw =
            baseRaw.dpi === analysisDpi
                ? baseRaw
                : await retention.materializeRawRasterPath(
                      document,
                      request.pageNumber,
                      signal,
                      dependencies,
                      baseRaw.totalPages,
                      analysisDpi,
                      pageSize,
                      claimId,
                  );
        if (canonicalRaw !== baseRaw) {
            rememberRasterClaim(request.pageNumber, analysisDpi);
        }
        const outputs = [0, 1].map((index) => ({
            outputPath: join(scratch, `clean-${index}.png`),
            metadataPath: join(scratch, `clean-${index}.json`),
        }));
        const manifestPath = join(scratch, 'manifest.json');
        const pageMetadataPath = join(scratch, 'page.json');
        const reusablePagePlan = resolveReusablePagePlan(
            request.options,
            request.layoutByPage,
            request.pagePlanEvidence === undefined ? undefined : {[String(request.pageNumber)]: request.pagePlanEvidence},
            request.pageNumber,
        );
        const rasterizedByMatching = boundedRasterizedByMatching;
        const lossless = request.options.preserveOriginalQuality === true && !rasterizedByMatching;
        const matchedCanvas = documentCanvas ?? undefined;
        const effectiveOptions =
            matchedCanvas === undefined && request.options.matchPageSize
                ? {
                      ...request.options,
                      matchPageSize: false,
                  }
                : request.options;
        const sourceBackgroundDpi = boundedRasterPage?.backgroundDpi;
        const sourceHasBilevelLayer = boundedRasterPage?.hasBilevelLayer === true;
        let trustedMrcLayers: IPdfMrcLayers | null = null;
        if (
            shouldExtractTrustedMrcForeground(request.options.outputMode, pageOverride.outputModeOverride) &&
            request.options.thickness === 0 &&
            request.options.autoDewarp !== true &&
            pageOverride.rotationDegrees === 0 &&
            (pageOverride.manualZones?.picture.length ?? 0) === 0 &&
            (pageOverride.manualZones?.fill.length ?? 0) === 0 &&
            sourceHasBilevelLayer &&
            dependencies.extractMrcLayers !== undefined &&
            // The page's own layers stand in for its pixels only under the
            // geometry proof conversion requires, so preview shows the
            // representation the output will have.
            pageSize !== undefined &&
            resolveSourceMrcReuseRejection(pageSize, boundedRasterPage) === undefined
        ) {
            const extractionStartedAt = performance.now();
            try {
                const extracted = await dependencies.extractMrcLayers(
                    document.sourcePdfPath,
                    request.pageNumber,
                    join(scratch, 'source-mrc-selection.png'),
                    join(scratch, 'source-mrc-background.png'),
                    signal,
                    logScanCleanupMessage,
                    undefined,
                    previewDecryptScope,
                );
                trustedMrcLayers =
                    extracted !== null && resolveSourceMrcLayerRejection(pageSize, extracted) === undefined ? extracted : null;
                logger.debug('Scan cleanup preview source-layer extraction', {
                    pageNumber: request.pageNumber,
                    reused: trustedMrcLayers !== null,
                    durationMs: Number((performance.now() - extractionStartedAt).toFixed(0)),
                });
            } catch (error) {
                if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                    throw error;
                }
                if ((error as {code?: unknown})?.code === 'SOURCE_REPLACED') {
                    throw error;
                }
                signal.throwIfAborted();
                logger.warn('Scan cleanup preview could not reuse compact MRC foreground, using raster reconstruction', {
                    pageNumber: request.pageNumber,
                    error: getErrorMessage(error),
                });
            }
        }
        const manifest = buildRunnableNativeScanCleanupManifest({
            operation: lossless ? 'analyze' : 'render',
            renderMode: 'preview',
            canvasScope: 'page',
            qualityPath: lossless ? 'lossless' : 'raster',
            options: effectiveOptions,
            experimental: {
                autoDewarp: request.options.autoDewarp ?? false,
                ...(request.options.autoDewarpDepth === undefined ? {} : {autoDewarpDepth: request.options.autoDewarpDepth}),
            },
            ...(matchedCanvas === undefined ? {} : {documentCanvas: matchedCanvas}),
            ...(rasterMaxPixels === undefined ? {} : {rasterMaxPixels}),
            pages: [
                {
                    inputPath: lossless ? canonicalRaw.path : inputPath,
                    analysisInputPath: canonicalRaw.path,
                    analysisDpi,
                    ...(trustedMrcLayers === null
                        ? {}
                        : {
                              trustedForegroundMaskPath: trustedMrcLayers.selectionMaskPath,
                              trustedMrcBackgroundPath: trustedMrcLayers.backgroundPath,
                          }),
                    pageNumber: request.pageNumber,
                    dpi: lossless ? analysisDpi : renderDpi,
                    sourceDpi,
                    sourceHasBilevelLayer,
                    ...(sourceBackgroundDpi === undefined ? {} : {sourceBackgroundDpi}),
                    facingPairGeometry: boundedGeometry?.facingPair ?? false,
                    requestedRenderDpi,
                    ...(request.detail === undefined
                        ? request.outputModeRecommendation === undefined
                            ? {}
                            : {resolvedOutputMode: request.outputModeRecommendation}
                        : {resolvedOutputMode: request.detail.outputMode}),
                    ...(request.softAlphaForegroundRecommendation === undefined
                        ? {}
                        : {preferSoftAlphaForeground: request.softAlphaForegroundRecommendation}),
                    ...(request.layoutByPage?.[String(request.pageNumber)] === undefined
                        ? {}
                        : {observedLayout: request.layoutByPage[String(request.pageNumber)]!}),
                    ...reusablePagePlan,
                    ...(request.placementAnchors === undefined ? {} : {placementAnchors: request.placementAnchors}),
                    pageMetadataPath,
                    outputs,
                    ...(request.documentPrior === undefined ? {} : {documentPrior: request.documentPrior}),
                    ...(!lossless || pageSize === undefined ? {} : {pdfPage: buildScanCleanupPdfPageGeometry(pageSize, sourceDpi)}),
                },
            ],
            allowedPathRoot: dependencies.nativeAllowedPathRoot ?? dependencies.getTempDir(),
        });
        await fileSystem.writeFile(manifestPath, JSON.stringify(manifest));
        await dependencies.runSidecar(binary, manifestPath, signal, logScanCleanupMessage, () => undefined, {
            allowedPathRoot: dependencies.nativeAllowedPathRoot ?? dependencies.getTempDir(),
        });
        const pageMetadata = decodeNativeScanCleanupPreviewPageMetadataJson(String(await dependencies.readFile(pageMetadataPath, 'utf8')));
        if (lossless) {
            return projectScanCleanupLosslessPreview({
                pageNumber: request.pageNumber,
                totalPages: baseRaw.totalPages,
                raw: {
                    width: baseRaw.width,
                    height: baseRaw.height,
                    bytes: baseRaw.bytes,
                },
                pageMetadata,
                previewWarningEvents,
                matchedCanvas,
                sourceDpi,
                renderDpi,
                requestedRenderDpi,
            });
        }
        const cleaned = [] as IScanCleanupPreviewResult['outputs'];
        const nativeOutputs: IBasePreviewAnalysis['outputs'] = {};
        const canonicalRasters: Partial<Record<IScanCleanupPreviewMetadata['half'], Uint8Array>> = {};
        let canonicalRasterBytes = 0;
        for (const output of outputs) {
            try {
                const nativeMetadata = decodeNativeScanCleanupPreviewOutputMetadataJson(
                    String(await dependencies.readFile(output.metadataPath, 'utf8')),
                );
                nativeOutputs[nativeMetadata.half] = nativeMetadata;
                const imageData = await readPreviewBytes(output.outputPath, dependencies);
                canonicalRasters[nativeMetadata.half] = imageData;
                canonicalRasterBytes += imageData.byteLength;
                cleaned.push({
                    imageData,
                    metadata: projectScanCleanupPreviewOutputMetadata(nativeMetadata, previewWarningEvents),
                });
            } catch (error) {
                if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
                    throw error;
                }
            }
        }
        const result: TScanCleanupPreviewWireResult = {
            pageNumber: request.pageNumber,
            totalPages: baseRaw.totalPages,
            rawWidthPx: baseRaw.width,
            rawHeightPx: baseRaw.height,
            pageMetadata: projectScanCleanupPreviewPageMetadata(pageMetadata, cleaned, request.options.autoDewarp === true),
            outputs: cleaned,
        };
        if (fallbackDetail) {
            const filtered =
                base === undefined
                    ? cleaned
                    : cleaned.filter((entry) => !isBasePreviewOutputEnlarged(base.outputs[entry.metadata.half], base.baseRenderDpi));
            return {
                ...result,
                outputs: filtered,
            };
        }
        signal.throwIfAborted();
        const artifacts = await persistBaseAnalysisArtifacts(nativeOutputs, canonicalRasters, signal, dependencies);
        const id = randomUUID();
        baseAnalysisCache.set(id, {
            id,
            request,
            documentCanvas,
            pins: 0,
            sourceStatIdentity: baseRaw.document.sourceStatIdentity,
            ...(baseRaw.document.rasterRecipeDigest === undefined ? {} : {rasterRecipeDigest: baseRaw.document.rasterRecipeDigest}),
            ...(result.outputs[0]?.metadata.outputMode === undefined ? {} : {outputMode: result.outputs[0].metadata.outputMode}),
            pageMetadata: result.pageMetadata,
            outputs: nativeOutputs,
            ...artifacts,
            // The retained mask, metadata and frozen request are what the byte budget counts.
            retainedBytes:
                canonicalRasterBytes + Buffer.byteLength(JSON.stringify(nativeOutputs)) + Buffer.byteLength(JSON.stringify(request)),
            baseRenderDpi: renderDpi,
        });
        pruneBaseAnalysisCache(baseAnalysisCache, scheduleBaseAnalysisRemoval);
        return {...result, basePreviewId: id, ...(matchedSizeReview === null ? {} : {matchedSizeReview})};
    } catch (error) {
        unprovenTermination = getUnprovenNativeTerminationDetail(error) !== undefined;
        throw error;
    } finally {
        let decryptDisposeError: unknown;
        try {
            await previewDecryptScope.dispose();
        } catch (disposeError) {
            if (getUnprovenNativeTerminationDetail(disposeError) !== undefined) {
                unprovenTermination = true;
                decryptDisposeError = disposeError;
            }
        }
        // An analysis evicted while this detail read it is removed by its last reader.
        if (pinned !== null && !unprovenTermination) {
            pinned.pins -= 1;
            if (pinned.pins === 0 && baseAnalysisCache.get(pinned.id) !== pinned) {
                scheduleBaseAnalysisRemoval(pinned);
            }
        }
        // A native reader whose stop is unproven may still hold these inputs.
        if (unprovenTermination) {
            logger.warn('Retaining scan-cleanup preview inputs until the native sidecar is reaped', {sourcePdfPath: request.sourcePdfPath});
        } else {
            await Promise.all(
                [...claimedRasterPages.values()].map(([pageNumber, dpi]) =>
                    retention.releaseRaster(document, pageNumber, dpi, claimId, claimedRasterView),
                ),
            );
            await retention.release(document, claimId);
            if (managedScratchPath === undefined) {
                await fileSystem.rm(scratch, {
                    recursive: true,
                    force: true,
                });
            }
        }
        if (decryptDisposeError !== undefined) {
            await Promise.reject(decryptDisposeError);
        }
    }
}
