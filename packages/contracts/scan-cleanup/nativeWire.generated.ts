// Generated from the evb-scan-cleanup Rust types; do not edit.
// Regenerate with `EVB_UPDATE_GENERATED=1 cargo test --manifest-path native/Cargo.toml -p evb-scan-cleanup generated_typescript`.

/**
 * Row-major affine mapping whose final row is `[0, 0, 1]`.
 */

export type Affine = { matrix: [[number, number, number], [number, number, number], [number, number, number]], };

/**
 * A wider view of the page than the one its primary analysis reads: the PDF
 * MediaBox around a CropBox. Sizes are in PDF points.
 */

export type AlternateView = { primaryWidthPoints: number, primaryHeightPoints: number, widthPoints: number, heightPoints: number, 
/**
 * The options the alternate raster is analyzed with, at its resolution.
 */
options: CleanupOptions, };

/**
 * One page analysis the engine needs next.
 */

export type AnalysisJob = { 
/**
 * The page's position in the document.
 */
index: number, view: AnalysisView, 
/**
 * Whether this analyzes the view again under the prior reconciliation chose.
 */
rerun: boolean, documentPrior?: DocumentPrior, };

export type AnalysisOutputMetadata = { half: PageHalf, sourceRegion: PixelRect, contentBox: PixelRect | null, contentDiagnostics?: ContentDiagnostics, textToneDiagnostics?: TextToneDiagnostics, cropRect: PixelRect, appliedMargins: AppliedMargins, inputWidthPx: number, inputHeightPx: number, 
/**
 * Present when the manifest page carries its PDF geometry for the
 * lossless route.
 */
pdfPlacement?: LosslessPlacement, 
/**
 * Print-frame landmarks measured after acquisition ownership, on the
 * entire upright source sheet.
 */
printLandmarks?: PrintLandmarks, };

export type AnalysisPurpose = "classification" | "page-plan";

/**
 * Which raster of the page a job reads.
 */

export type AnalysisView = "primary" | "alternate";

export type AppliedMargins = { leftPx: number, topPx: number, rightPx: number, bottomPx: number, };

export type AutomaticSkewDegrees = { full?: number | null, left?: number | null, right?: number | null, };

/**
 * The file type of an output's background destination: PPM or PGM by its
 * extension, PNG otherwise. A continuous-tone PPM is the managed handoff to
 * the PDF assembler, which JPEG-encodes it at once; a lossless PNG would be
 * encoded here only to be decoded again there.
 */

export type BackgroundFile = "png" | "ppm" | "pgm";

/**
 * Raw Auto-routing measurements from the canonical, at-most-256px routing
 * sample. These values intentionally describe the decision basis rather than
 * the working-resolution raster that receives the selected threshold.
 */

export type BinarizationDiagnostics = { route: BinarizationMode, robustContrast: number, illuminationDeviation: number, edgeDensity: number, estimatedStrokeWidthPx: number, darkBorderCoverage: number, otsuAdaptiveAgreement: number, spreadPlan?: SpreadBinarizationPlanDiagnostics, };

export type BinarizationMode = "otsu" | "sauvola" | "wolf" | "auto";

export type CanvasScope = "page" | "document";

/**
 * The certified split's leaf boundaries, normalized on the upright sheet's
 * width. The cut itself is the page's `automaticSplit`.
 */

export type CertifiedLeafBoundaries = { leftEndXNormalized: number, rightStartXNormalized: number, certification: CutterCertification, };

export type CleanupMetadata = { version: number, sourcePageIndex: number, half: PageHalf, detectedSkewDegrees: number, skewConfidence: number, skewApplied: boolean, manualSkew?: boolean, layoutClassification: LayoutClassification, layoutConfidence: number, cutterXPx: number | null, splitGeometry: Array<Polygon>, splitSeam?: SplitSeamPolyline, sourceRegion: PixelRect, contentBox: PixelRect | null, 
/**
 * Applied crop in deskewed/dewarped page-region coordinates.
 */
cropRect: PixelRect, contentDiagnostics?: ContentDiagnostics, appliedMargins: AppliedMargins, softMarginsPx: [number, number, number, number], uniformCanvas: boolean, canvasPolicy: MatchedCanvasPolicy, canvasOverflow: boolean, matchedCanvasTargetWidthPx: number | null, matchedCanvasTargetHeightPx: number | null, matchedCanvasTargetWidthPoints: number | null, matchedCanvasTargetHeightPoints: number | null, 
/**
 * Size the intrinsic raster takes on the matched canvas. A final run has
 * already resampled its raster to it; a preview reports it so the renderer
 * presents the page at the document's scale without a second render.
 */
matchedCanvasContentWidthPx: number | null, matchedCanvasContentHeightPx: number | null, 
/**
 * True when placement is anchored to the transformed optical content
 * rather than requiring the retained white raster rectangle to fit.
 */
matchedCanvasOpticalPlacement?: boolean, 
/**
 * Horizontal optical bounds in the intrinsic raster coordinate space.
 * Consumers use these with `intrinsicRasterWidthPx` to validate the
 * optical placement in canvas pixels.
 */
matchedCanvasOpticalContentLeftPx?: number, matchedCanvasOpticalContentRightPx?: number, matchedCanvasIntrinsicOverflowLeftPx?: number, matchedCanvasIntrinsicOverflowRightPx?: number, matchedCanvasIntrinsicOverflowTopPx?: number, 
/**
 * Canvas-grid columns excluded from the materialized source window at
 * the fold edge. Preview consumers apply the same source clip.
 */
foldClipLeftPx?: number, foldClipRightPx?: number, 
/**
 * Physical PDF rectangle for a source-grid continuous-tone raster. When
 * absent, assemblers retain the legacy behavior of covering the MediaBox.
 * The horizontal Ink landmark projected through this output's render
 * plan, in intrinsic raster pixels. Present only with a horizontal
 * anchor whose source point lands on this output.
 */
inkLandmarkIntrinsicXPx?: number, pdfImagePlacement?: PdfImagePlacement, 
/**
 * How the compact source page is placed when it is kept instead of this
 * raster. Reported for whole-page outputs of pages whose PDF geometry the
 * manifest carried.
 */
sourcePdfPlacement?: LosslessPlacement, outputMode: OutputMode, bilevelWritten?: boolean, layeredWritten?: boolean, layeredForegroundKind?: LayeredForegroundKind, layeredBackgroundDpi?: number, layeredForegroundDpi?: number, 
/**
 * Compatibility field for the explicit lossless source path. Fresh
 * raster cleanup never sets this bit, even when producer MRC layers are
 * supplied as analysis hints.
 */
trustedMrcBackgroundPreserved?: boolean, 
/**
 * Compatibility field for legacy consumers. Fresh raster cleanup keeps
 * producer selection masks as hints and never sets this bit.
 */
trustedSelectionApplied?: boolean, illuminationNormalized: boolean, textToneDiagnostics?: TextToneDiagnostics, faintStrokeMasks: [Array<number> | null, Array<number> | null], binarizationMode: BinarizationMode | null, binarizationDiagnostics: BinarizationDiagnostics | null, inkConsistencyDiagnostics?: InkConsistencyDiagnostics, despeckleFallback: boolean, forwardTransform: Affine | null, inverseTransform: Affine | null, dewarpModel: DewarpOptions | null, dewarpMapping: DewarpMappingGrid | null, dewarpConfidence: number | null, inputWidthPx: number, inputHeightPx: number, 
/**
 * Intrinsic, unpadded cleaned-raster width.
 */
outputWidthPx: number, 
/**
 * Intrinsic, unpadded cleaned-raster height.
 */
outputHeightPx: number, 
/**
 * Width of the raster before matched-canvas materialization. The
 * post-match output dimensions describe the content box, while this
 * field keeps OCR and PDF geometry tied to the visible source raster.
 */
intrinsicRasterWidthPx?: number, intrinsicRasterHeightPx?: number, 
/**
 * Actual preview payload bounds inside the full intrinsic output.
 */
renderRegion?: PixelRect, canvasWidthPx: number, canvasHeightPx: number, placementOffsetXPx: number, placementOffsetYPx: number, rotationDegrees: OrthogonalRotation, canvasScope: CanvasScope, resamplePasses: number, sourceDpi: number, renderDpi: number, requestedRenderDpi: number, rasterScaleLimited: boolean, 
/**
 * Unstructured diagnostics with no program logic or UI behind them.
 */
warnings: Array<string>, warningEvents: Array<CleanupWarningEvent>, sourceCleanupGeometry?: SourceCleanupGeometry, };

export type CleanupOptions = { dpi: number, sourceDpi?: number | null, sourceHasBilevelLayer?: boolean, sourceBackgroundDpi?: number | null, 
/**
 * The trusted MRC selection mask is known to be an incomplete ink
 * carrier (the producer authored a full-resolution background and left
 * detail there). Mixed composition keeps that background underneath and
 * stays safe; bilevel output must not adopt the selection as its ink.
 */
trustedSelectionIncomplete?: boolean, requestedRenderDpi?: number | null, 
/**
 * Optional preview tile in normalized final intrinsic-output space.
 */
renderCrop?: NormalizedRect | null, binarization: BinarizationMode, thickness: number, normalizeIllumination: boolean, despeckle: boolean, despeckleLevel?: DespeckleLevel, outputMode: OutputMode, 
/**
 * Locked Auto representation decision. `None` preserves native policy for
 * an explicitly selected Mixed mode.
 */
preferSoftAlphaForeground?: boolean | null, resolvedTextToneDiagnostics?: ResolvedTextToneDiagnostics, ocrMode: boolean, 
/**
 * OCR-only raster preparation: detect light text on a dark page and
 * otherwise pass the source raster through without scan cleanup.
 */
ocrPolarityOnly?: boolean, layout: LayoutMode, 
/**
 * The source PDF page is exactly two of the document's other pages side
 * by side, as a spread export lays out facing pages. It holds for the
 * page as authored, before any orthogonal rotation.
 */
facingPairGeometry?: boolean, manualSplit?: NormalizedSplit | null, automaticSplit?: NormalizedSplit | null, manualSkewDegrees?: number | null, manualContentBoxes: ManualContentBoxes, automaticSkewDegrees?: AutomaticSkewDegrees, automaticContentBoxes?: ManualContentBoxes, manualZones?: ManualZones, cropContent: boolean, matchPageSize: boolean, pageAlignment: PageAlignment, placementOverrides: PlacementOverrides, placementAnchors?: PlacementAnchors, 
/**
 * The page plan's measured source-space cleanup geometry: owned vertical
 * acquisition marks and the certified cut's leaf boundaries. A direct
 * request without it measures the same geometry from canonical pixels.
 */
sourceCleanupGeometry?: SourceCleanupGeometry | null, margins?: MarginsMm | null, dewarp?: DewarpOptions | null, experimental: ExperimentalOptions, rotationDegrees: OrthogonalRotation, excluded: boolean, skipBlankPages: boolean, maxPixels: number, maxDimensionPx: number, };

/**
 * Structured counterpart of `CleanupMetadata::warnings` for every condition
 * the pipeline aggregates or presents as a decision. Wording, units, and page
 * prefixes belong to the shared TypeScript formatter, so an event carries only
 * the parameters that sentence needs and never any user-facing text.
 */

export type CleanupWarningEvent = { "code": "matched-canvas-content-fitted", unit: WarningExtentUnit, contentWidth: number, contentHeight: number, innerWidth: number, innerHeight: number, documentCanvasWidth?: number, documentCanvasHeight?: number, } | { "code": "matched-canvas-margins-reduced" } | { "code": "matched-canvas-margins-unavailable" } | { "code": "matched-canvas-paper-downscaled", unit: WarningExtentUnit, scalePercentTenths: number, documentCanvasWidth: number, documentCanvasHeight: number, paperWidth?: number, paperHeight?: number, } | { "code": "matched-canvas-optical-centering-fallback" } | { "code": "matched-canvas-intrinsic-overflow", leftPx: number, rightPx: number, } | { "code": "matched-canvas-spread-headroom-trimmed", topPx: number, } | { "code": "matched-canvas-fold-columns-discarded", leftColumns: number, rightColumns: number, } | { "code": "render-dpi-limited", appliedDpiThousandths: number, requestedDpiThousandths: number, };

export type ClusterDimensions = { widthPx: number, heightPx: number, };

/**
 * A sheet that stayed whole although a strong cohort of same-geometry sheets
 * says it is a spread, because no cut could be verified on its own pixels.
 */

export type CohortConflict = { expectedClassification: CohortExpectedLayout, supportCount: number, consideredCount: number, reason: CohortConflictReason, verifiedSafeCutterRatio?: number, };

export type CohortConflictReason = "no-safe-cutter" | "content-crosses-gutter" | "ambiguous-layout";

export type CohortExpectedLayout = "single" | "spread";

export type ContentAcceptedTrim = { side: ContentTrimSide, iteration: number, score: number, threshold: number, contentDistanceSum: number, garbageDistanceSum: number, removedBlocks: Array<ContentBlockEvidence>, };

export type ContentBlockEvidence = { bounds: ContentDiagnosticRect, pictureMaskOverlapPixels: number, headingEvidence: boolean, grayscaleEvidence: boolean, textEvidence: boolean, };

export type ContentDiagnosticRect = { xPx: number, yPx: number, widthPx: number, heightPx: number, };

export type ContentDiagnostics = { sideConfidence: ContentSideConfidence, textMask: ContentTextMaskSummary, 
/**
 * Exact analysis-space detector box after every post-trim writer. Export
 * maps this box through source-pixel support and margin transforms; it is
 * not the final output crop rectangle. Absent means no detected crop box.
 */
shippedBounds?: ContentDiagnosticRect, acceptedTrims?: Array<ContentAcceptedTrim>, protectedBlocks?: Array<ContentBlockEvidence>, };

export type ContentSideConfidence = { left: number, top: number, right: number, bottom: number, };

export type ContentTextMaskSummary = { analysisWidthPx: number, analysisHeightPx: number, inkPixels: number, lineCount: number, bounds?: ContentDiagnosticRect, };

export type ContentTransform = { scale: number, translateX: number, translateY: number, };

export type ContentTrimSide = "left" | "top" | "right" | "bottom";

/**
 * How the engine arrived at a certified automatic cut.
 */

export type CutterCertification = "kept" | "fold-collapsed" | "repaired";

/**
 * Where a spread cohort's accepted cutters fall, as ratios of the oriented
 * analysis width, and where this page's nearest anchors put it.
 */

export type CutterCorridor = { lowRatio: number, highRatio: number, expectedRatio: number, anchorCount: number, consideredCount: number, };

export type DespeckleLevel = "off" | "cautious" | "normal" | "aggressive";

export type DetailPixelRect = { xPx: number, yPx: number, widthPx: number, heightPx: number, };

/**
 * Where a detail render's crop sits in the page it refines. The manifest
 * carries it beside the base files' paths; the browser engine's request
 * carries it beside the base rasters themselves.
 */

export type DetailRenderGeometry = { sourceCrop: DetailPixelRect, fullSourceWidthPx: number, fullSourceHeightPx: number, scale: number, renderRegion: DetailPixelRect, sampledRegion: DetailPixelRect, };

export type DetailRenderPlan = { baseMetadataPath: string, baseRasterPath: string, 
/**
 * Canonical cleaned base-preview raster for this output half. Detail
 * rendering replays its source-to-cleaned transfer instead of rebuilding
 * illumination and text-tone decisions from a viewport crop.
 */
baseCleanedRasterPath?: string | null, sourceCrop: DetailPixelRect, fullSourceWidthPx: number, fullSourceHeightPx: number, scale: number, renderRegion: DetailPixelRect, sampledRegion: DetailPixelRect, };

export type DewarpMappingGrid = { columns: number, rows: number, outputOrigin: Point, outputWidth: number, outputHeight: number, outputToSource: Array<Point>, sourceToOutput: Array<Point>, };

export type DewarpOptions = { 
/**
 * Directrix points use source-rotated page coordinates: after the page's
 * orthogonal rotation, before region placement, deskew, dewarp, or crop.
 */
topCurve: Array<Point>, bottomCurve: Array<Point>, depth: number, };

/**
 * The one rectangle and pixel grid every matched output of this document is
 * normalized onto. The owning process measures it from the source page
 * geometry so a preview and the final run place their pages identically.
 */

export type DocumentCanvas = { widthPoints: number, heightPoints: number, widthPx: number, heightPx: number, };

export type DocumentInkSample = { metrics: StrokeMassMetrics, width: number, height: number, };

export type DocumentPrior = { dominantLayout: LayoutClassification, cutterRatioMedian?: number | null, clusterDims: ClusterDimensions, agreementStrength: number, 
/**
 * Robust document-level body-text calibration, measured in the analysis
 * raster's effective-DPI pixels. These anchors let a spread share one
 * threshold scale without making a noisy leaf's local estimate the
 * document policy.
 */
strokeWidthMedianPx?: number | null, xHeightMedianPx?: number | null, 
/**
 * Present only on a spread prior whose cohort passed the gate that lets
 * it back a cut on a page whose own evidence abstained: enough accepted
 * spread anchors, a dominant share of the informative votes and a stable
 * band of cutters. The page still has to show a clean cut inside it.
 */
cutterCorridor?: CutterCorridor | null, };

/**
 * The estimated full text frame from the longest coherent body spans.
 */

export type EstimatedFrame = { leftXNormalized: number, rightXNormalized: number, };

export type ExperimentalOptions = { autoDewarp: boolean, autoDewarpDepth?: number | null, };

export type FoldBand = { "status": "measured", leftXPx: number, rightXPx: number, } | { "status": "unmeasured", reason: FoldBandUnmeasuredReason, nominalHalfWidthPx: number, };

export type FoldBandUnmeasuredReason = "not-applicable" | "no-fold-evidence" | "fold-evidence-unquantified" | "cutter-invalidated" | "measurement-unavailable";

/**
 * Full-batch eligible MRC page entry supplied when a chunked render manifest
 * calibrates `DocumentInkPrior` across the whole batch before later chunks
 * reuse that resolved prior directly.
 */

export type InkCalibrationPage = { sourcePageIndex: number, trustedForegroundMaskPath: string, trustedMrcBackgroundPath: string, maxPixels: number, maxDimensionPx: number, };

export type InkConsistencyDiagnostics = { priorSampleCount: number, priorSurvivalMedian: number, survivalBefore: number, survivalAfter: number, addedInkPixels: number, applied: boolean, };

/**
 * On a whole-sheet fallback only: the one leaf a verified clean cut leaves
 * holding content, the other being empty paper, and that cut as a fraction of
 * the sheet's width. Keeping the half anywhere else, such as the middle of an
 * off-center sheet, could slice the content the cut was verified to clear.
 */

export type KeepHalfSuggestion = { side: LeafSide, cutterRatio: number, };

export type LayeredForegroundKind = "stencil" | "soft-alpha" | "source-mrc";

export type LayoutClassification = "single-uncut-page" | "page-with-offcut" | "two-page-spread";

/**
 * What a page's layout rests on. A fallback is not proof: the detector
 * looked for a spread, could not verify one, and kept the whole sheet.
 */

export type LayoutDecisionBasis = "local-evidence" | "explicit-override" | "cohort-reconciled" | "abstention-fallback";

export type LayoutMode = "auto" | "force-single" | "page-with-offcut" | "keep-left" | "keep-right" | "force-two-page";

/**
 * One leaf of a sheet.
 */

export type LeafSide = "left" | "right";

/**
 * The window `split-pages` cuts from the source page and the transform it
 * applies first, plus the conditions the placement had to report.
 */

export type LosslessPlacement = { cropRect: PdfRect, contentTransform?: ContentTransform, 
/**
 * The crop this output owns, in the source page's unrotated user space,
 * when the page box is a canvas around it. `split-pages` clips the
 * page's paint to it, so the canvas margin stays paper.
 */
sourceClipRect?: PdfRect, 
/**
 * The content changed scale to reach the canvas.
 */
contentScaled: boolean, warningEvents?: Array<CleanupWarningEvent>, preview?: PreviewPlacement, };

export type ManifestV3 = { version: number, operation: Operation, analysisPurpose?: AnalysisPurpose, renderMode: RenderMode, canvasScope: CanvasScope, documentCanvas?: DocumentCanvas | null, 
/**
 * Physical memory of the host that authored this manifest. The sidecar has
 * no portable way to read it, so the owning process reports it here and the
 * worker pool and stage cache are sized from it. Absent for direct CLI
 * invocations, which then size themselves conservatively.
 */
hostMemoryBytes?: number | null, 
/**
 * Number of Analyze page inputs the owning process keeps staged at once.
 *
 * Present only when that process stages replayable page rasters through
 * the lease protocol: the sidecar announces `page-input-required` for an
 * absent input, waits for the producer to publish it, and announces
 * `page-input-released` once it has finished reading it. Because the
 * producer can always re-render the same deterministic raster, an input
 * released here is replayable rather than consumed, which is what keeps a
 * bounded window from changing any classification. Absent means every
 * Analyze input must already exist, which is the direct-CLI contract.
 */
stagedInputWindow?: number | null, 
/**
 * Largest staged Analyze input the owning process will publish, in pixels.
 *
 * The sidecar sizes its page pool from the largest input it can measure,
 * but under a staged window most inputs are still unrendered when that
 * decision is made. The producer already knows every page's raster
 * geometry, so it declares the document's peak here and the memory-derived
 * bound stays a document fact instead of a staging-order accident.
 */
stagedInputPeakPixels?: number | null, 
/**
 * Optional full-batch eligible MRC page list used to calibrate the
 * document-level ink prior when rendering a batch in bounded chunks.
 */
inkCalibrationPages?: Array<InkCalibrationPage> | null, 
/**
 * Optional resolved document-level ink prior returned by an earlier
 * calibrating chunk (or loaded from a checkpoint) and reused verbatim by
 * later chunks so chunked rendering matches a monolithic batch.
 */
documentInkPrior?: ResolvedDocumentInkPrior | null, pages: Array<Page>, };

export type ManualContentBoxes = { full?: NormalizedRect | null, left?: NormalizedRect | null, right?: NormalizedRect | null, };

/**
 * Manual mask overrides use ScanTailor's stable three-pass ordering:
 * ERASER1 (force binary), PAINTER2 (force picture), then ERASER3 and fill
 * zones (force binary). Array order therefore cannot change layer priority.
 */

export type ManualZones = { picture: Array<PictureZone>, fill: Array<NormalizedZonePolygon>, };

export type MarginsMm = { leftMm: number, topMm: number, rightMm: number, bottomMm: number, };

export type MatchedCanvasPolicy = "intrinsic" | "strict-maximum";

export type NativeErrorCode = "encrypted" | "needs-password" | "too-large" | "corrupt-xref" | "unsupported-filter" | "no-pages" | "invalid-request" | "io" | "timeout" | "panic" | "native-failure";

export type NormalizedRect = { xNormalized: number, yNormalized: number, widthNormalized: number, heightNormalized: number, rotationDegrees: OrthogonalRotation, };

export type NormalizedSplit = { xNormalized: number, rotationDegrees: OrthogonalRotation, };

export type NormalizedZonePoint = { xNormalized: number, yNormalized: number, };

export type NormalizedZonePolygon = { points: Array<NormalizedZonePoint>, rotationDegrees: OrthogonalRotation, };

export type Operation = "analyze" | "render";

export type OrthogonalRotation = 0 | 90 | 180 | 270;

export type OuterMarginSide = "left" | "right";

export type OutputMode = "bw" | "mixed" | "grayscale" | "color" | "auto";

/**
 * The raw measurements and signed gate margins behind an automatic output-mode
 * decision. Positive margins satisfy a lower-bound gate. Negative margins
 * satisfy an upper-bound gate. Keeping the values in page metadata makes an
 * Auto decision reproducible instead of exposing only its final label.
 */

export type OutputModeDiagnostics = { rule: OutputModeRule, fallbackUsed: boolean, analysisWidth: number, analysisHeight: number, otsuThreshold: number, darkMean: number, lightMean: number, midtoneLower: number, midtoneUpper: number, p01: number, p50: number, p99: number, bimodality: number, midtoneFraction: number, relativeMidtoneFraction: number, modeDistance: number, inkFraction: number, edgeFraction: number, robustLuminanceRange: number, coloredFraction: number, largestColorComponentPixels: number, meanSaturation: number, pictureFraction: number, textLineCount: number, significantColor: boolean, significantPicture: boolean, pictureGateMargin: number, tonalMidtoneGateMargin: number, strongBimodalityGateMargin: number, confidentTextBimodalityMargin: number, confidentTextModeDistanceMargin: number, confidentTextMidtoneMargin: number, denseTextLineMargin: number, denseTextBimodalityMargin: number, denseTextModeDistanceMargin: number, denseTextMidtoneMargin: number, outsideTonalFraction: number, outsideTonalLargestComponentFraction: number, outsideTonalLargestComponentWidthFraction: number, outsideTonalLargestComponentHeightFraction: number, coherentOutsideTonalRegion: boolean, destructiveModeTonalVeto: boolean, protectedTextBlockCount: number, protectedTextBlockPictureOverlapPixels: number, protectedTextBlockPictureOverlapFraction: number, mixedOwnershipIndependentPictureEvidence: boolean, mixedOwnershipVeto: boolean, sourceDpi: number, analysisDpi: number, calibratedSourceStrokeWidthPx: number, calibratedSourceXHeightPx: number, softEdgeToInkRatio: number, bilevelFidelityVeto: boolean, };

export type OutputModeRecommendationReason = "blank" | "color-chroma" | "text-with-pictures" | "continuous-tone" | "bimodal-text" | "uncertain-tonal";

export type OutputModeRule = "blank" | "color-text-with-pictures" | "color" | "text-with-pictures" | "picture" | "sparse-text" | "continuous-tone" | "confident-text" | "dense-text" | "strong-single-line-text" | "spatial-tone" | "bilevel-fidelity" | "mixed-ownership-veto" | "uncertain-fallback";

/**
 * The planes one output's destination takes besides its composite and
 * metadata, which every destination takes. The CLI reads them off a manifest
 * output's paths; the browser engine off its request.
 */

export type OutputPlanes = { bilevel?: boolean, background?: BackgroundFile | null, foregroundMask?: boolean, foregroundAlpha?: boolean, pictureMask?: boolean, tonePreservationAlpha?: boolean, };

/**
 * One owned ribbon: base64 of packed little-endian u16 `(y, left, right)`
 * knots in strictly increasing `y`.
 */

export type OwnershipRibbon = { knots: string, };

export type Page = { inputPath: string, 
/**
 * Fixed-resolution PDF render that owns analysis and Auto-routing.
 * Raster/image callers omit it because input_path is already canonical.
 */
analysisInputPath?: string | null, analysisDpi?: number | null, 
/**
 * White samples in this extracted one-bit PDF soft mask select the
 * source MRC foreground. It shares input_path's unrotated page grid.
 */
trustedForegroundMaskPath?: string | null, 
/**
 * Native-resolution continuous-tone background extracted from the same
 * compact MRC page as trusted_foreground_mask_path.
 */
trustedMrcBackgroundPath?: string | null, sourcePageIndex: number, pageMetadataPath: string, 
/**
 * Any serialized dewarp directrices inside `options` are authored in
 * source-rotated page coordinates (before deskew, dewarp, and crop).
 */
options: CleanupOptions, documentPrior?: DocumentPrior | null, detailRenderPlan?: DetailRenderPlan | null, 
/**
 * The source page's PDF geometry. When present, outputs also report their
 * placement in PDF points for the lossless assembler.
 */
pdfPage?: PdfPageGeometry | null, 
/**
 * Where the owning process publishes the page's alternate view raster
 * once the engine announces that lease; an empty file declines it.
 */
alternateInputPath?: string | null, 
/**
 * A wider view an analysis may read when the primary one seems to hide
 * a spread.
 */
alternateView?: AlternateView | null, outputs: Array<PageOutput>, };

export type PageAlignment = "top-left" | "top-center" | "top-right" | "center-left" | "center" | "center-right" | "bottom-left" | "bottom-center" | "bottom-right" | "ink";

export type PageHalf = "full" | "left" | "right";

export type PageOutput = { outputPath: string, metadataPath: string, bilevelOutputPath?: string | null, backgroundOutputPath?: string | null, foregroundMaskOutputPath?: string | null, foregroundAlphaOutputPath?: string | null, pictureMaskOutputPath?: string | null, tonePreservationAlphaOutputPath?: string | null, };

/**
 * One page's result metadata, as a manifest writes it to the page's metadata
 * file. The browser engine hands an analysis back to plan the next step, so
 * every field the file carries round-trips exactly; the skipped fields are
 * reconciliation inputs the file never carries, which travel beside it as a
 * [`ReconciliationCandidate`](crate::engine::batch_reconciliation::ReconciliationCandidate).
 */

export type PageResultMetadata = { version: number, sourcePageIndex: number, layoutClassification: LayoutClassification, layoutConfidence: number, cutterXPx: number | null, splitSeam: SplitSeamPolyline | null, rotationDegrees: OrthogonalRotation, canvasScope: CanvasScope, excluded: boolean, blankOutputsSkipped: number, outputCount: number, outputs?: Array<AnalysisOutputMetadata>, tier1Verdict: LayoutClassification, reconciled: boolean, clusterAgreement: number, splitDiagnostics: SplitDiagnostics, documentPrior: DocumentPrior | null, textAxis: TextAxisHint | null, recommendedOutputMode: OutputMode | null, recommendedOutputModeConfidence: number | null, recommendedOutputModeReason: OutputModeRecommendationReason | null, softAlphaForegroundRecommendation: boolean | null, outputModeDiagnostics: OutputModeDiagnostics | null, 
/**
 * The analysis is of the page's alternate view, which proved a spread
 * its primary view hid.
 */
alternateView?: boolean, 
/**
 * What the layout rests on. Absent from results written before it was
 * recorded, which reads as unknown, never as proof.
 */
layoutDecisionBasis?: LayoutDecisionBasis, 
/**
 * The page's own first-pass confidence, kept beside the reconciled one.
 */
firstPassConfidence?: number, 
/**
 * Present only while the page stays unresolved against a strong cohort.
 */
cohortConflict?: CohortConflict, 
/**
 * On a whole-sheet fallback only: the one leaf a verified clean cut
 * leaves holding content, the other being empty paper.
 */
suggestedKeepHalf?: KeepHalfSuggestion, 
/**
 * The page plan's measured source-space cleanup geometry: owned vertical
 * acquisition marks and the certified cut's leaf boundaries.
 */
sourceCleanupGeometry?: SourceCleanupGeometry, };

export type PageStageTimings = { decodeMs?: number, analysisLevelMs?: number, normalizationMs?: number, illuminationPreparationMs?: number, layoutNormalizationMs?: number, calibrationMs?: number, pictureMaskMs?: number, modeRecommendationMs?: number, qualityNormalizationMs?: number, textAxisMs?: number, splitMs?: number, deskewMs?: number, contentMs?: number, rasterizationMs?: number, maskRasterizationMs?: number, binarizationMs?: number, thresholdPreparationMs?: number, thresholdingMs?: number, binaryPostprocessMs?: number, mixedCompositionMs?: number, outputProcessingMs?: number, renderMs?: number, writeMs?: number, };

export type PdfImagePlacement = { xPoints: number, yPoints: number, widthPoints: number, heightPoints: number, };

/**
 * The source page's view box in PDF user space, its display rotation, and the
 * resolution of its raster, which is the grid margins are fitted on.
 */

export type PdfPageGeometry = { xPoints: number, yPoints: number, widthPoints: number, heightPoints: number, rotation: number, sourceDpi: number, userUnit?: number, };

export type PdfRect = { x: number, y: number, width: number, height: number, };

export type PictureZone = { polygon: NormalizedZonePolygon, layer: PictureZoneLayer, };

export type PictureZoneLayer = "eraser1" | "painter2" | "eraser3";

export type PixelRect = { xPx: number, yPx: number, widthPx: number, heightPx: number, };

/**
 * Where `ink` places one leaf. `yNormalized` is how far down the margin box
 * the leaf's ink top goes, as a fraction of the box's height. `x` names a
 * source landmark and where its print frame puts it, as a signed physical
 * offset from the usable canvas midpoint. Either axis may be absent; an
 * absent axis keeps the ordinary Ink behaviour on it. The caller owns the
 * measurement and the document-wide calibration behind both; native only
 * places what it is told.
 */

export type PlacementAnchor = { yNormalized?: number, x?: PlacementAnchorX, };

/**
 * A horizontal Ink anchor: the source landmark lands this many physical
 * points from the usable canvas midpoint.
 */

export type PlacementAnchorX = { source: SheetPoint, targetOffsetPoints: number, landmark: PrintLandmarkKind, };

export type PlacementAnchors = { full?: PlacementAnchor | null, left?: PlacementAnchor | null, right?: PlacementAnchor | null, };

export type PlacementOverrides = { full?: PageAlignment | null, left?: PageAlignment | null, right?: PageAlignment | null, };

/**
 * Floating-point point in pixel-center coordinates; integer pixels are centered at `(x + .5, y + .5)`.
 */

export type Point = { x: number, y: number, };

export type Polygon = { points: Array<Point>, };

/**
 * Where one lossless output lands on the preview's pixel canvas.
 */

export type PreviewPlacement = { canvasWidthPx: number, canvasHeightPx: number, contentWidthPx: number, contentHeightPx: number, offsetXPx: number, offsetYPx: number, margins: AppliedMargins, canvasOverflow: boolean, };

/**
 * The print-frame landmark a horizontal anchor names.
 */

export type PrintLandmarkKind = "body-left" | "body-right" | "head-center";

/**
 * One leaf's landmarks on the entire upright source sheet.
 */

export type PrintLandmarks = { bodyLeft?: SheetPoint, bodyRight?: SheetPoint, headCenter?: SheetPoint, estimatedFrame?: EstimatedFrame, bodyRows: number, leftSupport: number, rightSupport: number, };

export type Progress = { stage: ProgressStage, 
/**
 * Distinct completed (or analyzed) page count, monotone across concurrent
 * workers even when `page_number` finishes out of source order.
 */
completedPages: number, totalPages: number, pageNumber?: number, subPageStage?: SubPageStage, outputPaths?: Array<string>, classification?: LayoutClassification, confidence?: number, cutterXPx?: number, tier1Verdict?: LayoutClassification, reconciled?: boolean, clusterAgreement?: number, documentPrior?: DocumentPrior, textAxis?: TextAxisHint, stageTimings?: PageStageTimings, recommendedOutputMode?: OutputMode, recommendedOutputModeConfidence?: number, recommendedOutputModeReason?: OutputModeRecommendationReason, softAlphaForegroundRecommendation?: boolean, outputModeDiagnostics?: OutputModeDiagnostics, 
/**
 * A lease of the page's alternate view raster rather than its input.
 */
alternateView?: boolean, };

export type ProgressEnvelope = { version: number, type: string, progress: Progress, };

export type ProgressStage = "started" | "page-started" | "page-stage" | "page-analyzed" | "page-complete" | "page-input-required" | "page-input-released" | "completed";

/**
 * What document reconciliation reads from one analyzed page. The browser
 * engine returns it beside the page's metadata, which does not carry it.
 */

export type ReconciliationCandidate = { cutterX: number | null, tier1Verdict: LayoutClassification, tier1Confidence: number, candidateCutterRatio: number | null, whitespaceScore: number, rotatedWidth: number, rotatedHeight: number, calibrationStrokeWidthPx: number | null, calibrationXHeightPx: number | null, reconciliationEligible: boolean, excluded: boolean, documentPrior: DocumentPrior | null, 
/**
 * What the first pass rests on. A whole-sheet fallback casts no vote.
 */
tier1Basis: LayoutDecisionBasis, };

export type RenderMode = "preview" | "final";

/**
 * Resolved document-level ink prior transferred across chunked render
 * manifests and witness-bound checkpoints so chunked and resumed renders match
 * a monolithic batch bit-for-bit.
 */

export type ResolvedDocumentInkPrior = { "status": "none" } | { "status": "calibrated", sampleCount: number, survivalP10: number, survivalMedian: number, survivalP90: number, referenceWidth: number, referenceHeight: number, };

export type ResolvedTextToneDiagnostics = { full?: TextToneDiagnostics | null, left?: TextToneDiagnostics | null, right?: TextToneDiagnostics | null, };

export type ResultEnvelope = { version: number, type: string, result: ResultPayload, };

export type ResultPayload = { "status": "success", completedPages: number, totalPages: number, documentInkPrior?: ResolvedDocumentInkPrior, } | { "status": "failure", code: NativeErrorCode, message: string, };

/**
 * A point on the entire upright source sheet, normalized on its width and
 * height.
 */

export type SheetPoint = { xNormalized: number, yNormalized: number, };

export type SourceCleanupGeometry = { schemaVersion: number, 
/**
 * The upright orientation the record was measured under.
 */
rotationDegrees: OrthogonalRotation, 
/**
 * The canonical analysis grid the ribbons were measured on.
 */
gridWidthPx: number, gridHeightPx: number, leafBoundaries?: CertifiedLeafBoundaries, 
/**
 * Empty is a measured verdict: the page owns no vertical mark.
 */
verticalOwnership: Array<OwnershipRibbon>, };

export type SplitDiagnostics = { foldBand: FoldBand, analysisDpi: number, deskewAngleDegrees: number, deskewConfidence: number, cutterSlope: number, leftDeskewAngleDegrees: number, rightDeskewAngleDegrees: number, leftDeskewConfidence: number, rightDeskewConfidence: number, whitespaceX: number, foldX: number, decisionX: number, whitespaceScore: number, bilateralScore: number, leftPageScore: number, rightPageScore: number, leftContentScore: number, rightContentScore: number, leftSurfaceScore: number, rightSurfaceScore: number, leftInkPixels: number, rightInkPixels: number, leftOuterMarginScore: number, rightOuterMarginScore: number, outerMarginScore: number, gutterScore: number, agreementScore: number, foldScore: number, gutterDarknessScore: number, softGutterScore: number, softGutterCoverage: number, softGutterContinuity: number, softGutterMeanDepression: number, sparseGutterScore: number, sparseGutterCoverage: number, sparseGutterContinuity: number, sparseGutterMeanDepression: number, aspectRatio: number, aspectSpreadScore: number, aspectSingleScore: number, independentSpreadCues: number, offcutBoundaryScore: number, offcutEmptyScore: number, offcutPopulatedScore: number, offcutWidthScore: number, offcutNoTextRowsScore: number, alternativeProduct: number, evidenceProduct: number, whitespaceGatePassed: boolean, centralPositionGatePassed: boolean, bilateralGatePassed: boolean, outerMarginGatePassed: boolean, gutterGatePassed: boolean, independentGutterGatePassed: boolean, aspectSupportGatePassed: boolean, evidenceAgreementGatePassed: boolean, outerMarginRecovery: boolean, outerMarginWeakEdge: OuterMarginSide | null, sparseSpreadRecovered: boolean, abstained: boolean, };

/**
 * Optional diagnostic geometry for a non-straight page seam. The existing
 * cutter and page polygons remain the rendering contract; consumers that do
 * not know about this additive field continue to cut at `cutterXPx`.
 */

export type SplitSeamPolyline = { points: Array<Point>, };

export type SpreadBinarizationPlanDecision = "sharedJoint" | "perLeafAnchorDrift" | "perLeafRadiusDrift" | "perLeafFaintInkDrift";

export type SpreadBinarizationPlanDiagnostics = { route: BinarizationMode, thresholdAnchor: number, thresholdRadius: number, strokeWidthAnchorPx: number, xHeightAnchorPx: number, documentAnchor: boolean, jointCandidateRoute: BinarizationMode, leftCandidateRoute: BinarizationMode, rightCandidateRoute: BinarizationMode, decision: SpreadBinarizationPlanDecision, };

export type StrokeMassMetrics = { inkFraction: number, erosionSurvival: number, };

/**
 * Fine-grained processing stage inside a single page's analysis or render.
 */

export type SubPageStage = "decode" | "background" | "analyze" | "deskew" | "render" | "encode";

export type TextAxisHint = { sideways: boolean, confidence: number, };

export type TextToneDiagnostics = { applied: boolean, rule: TextToneRule, textLineCount: number, textInkPixels: number, pictureFraction: number, outsideMidtoneFraction: number, outsideMidtoneLargestComponentFraction: number, outsideMidtoneLargestComponentWidthFraction: number, outsideMidtoneLargestComponentHeightFraction: number, inkAnchor?: number | null, blackPoint?: number | null, slope?: number | null, };

export type TextToneRule = "applied" | "picture-evidence" | "insufficient-text" | "tonal-mass-outside-text" | "already-dark";

/**
 * Unit a warning event's physical extents are measured in. Native placement
 * works on the canvas pixel grid; the lossless path measures the same
 * conditions in PDF points.
 */

export type WarningExtentUnit = "px" | "pt";

/**
 * One page of a document analysis.
 */

export type WasmAnalysisPageV3 = { 
/**
 * The options its primary analysis runs with.
 */
options: CleanupOptions, sourcePageIndex: number, documentPrior?: DocumentPrior, 
/**
 * Where the finished analysis is placed on the PDF page.
 */
pdfPage?: PdfPageGeometry, alternateView?: AlternateView, };

/**
 * What an analysis returns beside its page metadata.
 */

export type WasmAnalyzePageDetailsV2 = { reconciliation: ReconciliationCandidate, };

/**
 * An analyze request: one page of an analyze manifest's first pass, or its
 * rerun under the document prior reconciliation chose.
 */

export type WasmAnalyzePageRequestV2 = { options: CleanupOptions, sourcePageIndex: number, canvasScope: CanvasScope, analysisPurpose?: AnalysisPurpose, documentPrior?: DocumentPrior | null, };

/**
 * One analysis a plan asked for, as the analyze operation returned it: its
 * page metadata JSON verbatim, so every value round-trips exactly, or none
 * where the host could not supply an alternate raster.
 */

export type WasmPageAnalysisV3 = { job: AnalysisJob, pageMetadataJson?: string, reconciliation?: ReconciliationCandidate, };

/**
 * One analyze manifest's pages and the analyses its plan has asked for.
 */

export type WasmPlanAnalysisRequestV3 = { renderMode: RenderMode, documentCanvas?: DocumentCanvas, pages: Array<WasmAnalysisPageV3>, analyses?: Array<WasmPageAnalysisV3>, };

/**
 * The analyses to run next, or every page's finished metadata JSON, exactly
 * as an analyze manifest writes its page files.
 */

export type WasmPlanAnalysisResultV3 = { "kind": "analyze", jobs: Array<AnalysisJob>, } | { "kind": "finished", pages: Array<string>, };

/**
 * The resolved document-level ink prior reduced from page samples.
 */

export type WasmReduceInkPriorDetailsV3 = { documentInkPrior: ResolvedDocumentInkPrior, };

/**
 * Reduces per-page ink samples into a document-level ink prior.
 */

export type WasmReduceInkPriorRequestV3 = { samples: Array<DocumentInkSample | null>, };

/**
 * Per-page document ink consistency evidence passed to a render request.
 */

export type WasmRenderInkConsistencyV3 = { documentInkPrior: ResolvedDocumentInkPrior, sourceSample?: DocumentInkSample | null, };

/**
 * A render request: one page of a render manifest. Its input raster is the
 * `input` attachment; the separate analysis plane, the producer MRC layers
 * and a detail render's base are their own attachments.
 */

export type WasmRenderPageRequestV2 = { options: CleanupOptions, sourcePageIndex: number, canvasScope: CanvasScope, renderMode: RenderMode, 
/**
 * The resolution of the fixed analysis plane: the `analysis` attachment,
 * or the input itself when `analysisIsInput` is set.
 */
analysisDpi?: number | null, analysisIsInput?: boolean, documentPrior?: DocumentPrior | null, documentCanvas?: DocumentCanvas | null, 
/**
 * The trusted foreground selection is a PDF JBIG2 generic region, which
 * the CLI recognizes by its `.jb2e` file type, rather than a raster.
 */
trustedForegroundJbig2?: boolean, detailRenderPlan?: DetailRenderGeometry | null, pdfPage?: PdfPageGeometry | null, 
/**
 * Each output destination's planes, as a manifest page's `outputs` list
 * them. Absent, every output takes its composite only, as the direct
 * CLI's destinations do.
 */
outputs?: Array<OutputPlanes> | null, 
/**
 * Optional document-wide ink prior and source sample for stabilizing a
 * thin producer-authored bilevel foreground. Absent keeps uncalibrated
 * rendering behavior.
 */
inkConsistency?: WasmRenderInkConsistencyV3 | null, 
/**
 * When true on a single-output render, runs `OrientationNet` on the
 * published composite plane and returns `{"orientation": ...}` in
 * `detailsJson`. Orientation errors are isolated so preprocessing still
 * succeeds with `orientation: null`.
 */
detectOrientation?: boolean, 
/**
 * When true on a single-output render, runs `PageLayoutNet` on the
 * published composite plane in-memory (unless `detectOrientation` was also
 * requested and predicted a high-confidence non-zero rotation) and returns
 * `{"layoutAnalysis": ...}` in `detailsJson`. Layout errors are isolated
 * so preprocessing still succeeds with `layoutAnalysis: null`.
 */
analyzeLayout?: boolean, };

/**
 * The ink sample returned for one producer MRC page, or null when ineligible,
 * incomplete, or carrying no body text.
 */

export type WasmSampleInkDetailsV3 = { sample: DocumentInkSample | null, };

/**
 * Samples one producer MRC page for document-wide ink calibration.
 */

export type WasmSampleInkRequestV3 = { sourcePageIndex: number, outputMode: OutputMode, sourceHasBilevelLayer: boolean, thickness: number, maxPixels: number, maxDimensionPx: number, 
/**
 * The trusted foreground selection is a PDF JBIG2 generic region, which
 * the CLI recognizes by its `.jb2e` file type, rather than a raster.
 */
trustedForegroundJbig2?: boolean, };
