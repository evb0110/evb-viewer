// Scan-cleanup contract wire types trimmed to the live surface.

/**
 * Row-major affine mapping whose final row is `[0, 0, 1]`.
 */

export type Affine = { matrix: [[number, number, number], [number, number, number], [number, number, number]], };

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

export type AppliedMargins = { leftPx: number, topPx: number, rightPx: number, bottomPx: number, };

export type AutomaticSkewDegrees = { full?: number | null, left?: number | null, right?: number | null, };

/**
 * Raw Auto-routing measurements from the canonical, at-most-256px routing
 * sample. These values intentionally describe the decision basis rather than
 * the working-resolution raster that receives the selected threshold.
 */

export type BinarizationDiagnostics = { route: BinarizationMode, robustContrast: number, illuminationDeviation: number, edgeDensity: number, estimatedStrokeWidthPx: number, darkBorderCoverage: number, otsuAdaptiveAgreement: number, spreadPlan?: SpreadBinarizationPlanDiagnostics, captureDetailApplied?: boolean, };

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
 * Display size on the matched canvas, in canvas pixels. Previews and
 * PDF image placements can retain a different intrinsic sample grid.
 * Use the raster dimensions to read the actual stored samples.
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
facingPairGeometry?: boolean, manualSplit?: NormalizedSplit | null, automaticSplit?: NormalizedSplit | null, manualSkewDegrees?: number | null, manualContentBoxes: ManualContentBoxes, automaticSkewDegrees?: AutomaticSkewDegrees, automaticContentBoxes?: ManualContentBoxes, sizeVotingContentBoxes?: ManualContentBoxes, manualZones?: ManualZones, cropContent: boolean, matchPageSize: boolean, pageAlignment: PageAlignment, placementOverrides: PlacementOverrides, placementAnchors?: PlacementAnchors, 
/**
 * The page plan's measured source-space cleanup geometry: owned vertical
 * acquisition marks and the certified cut's leaf boundaries. A direct
 * request without it measures the same geometry from canonical pixels.
 */
sourceCleanupGeometry?: SourceCleanupGeometry | null, margins?: MarginsMm | null, dewarp?: DewarpOptions | null, experimental: ExperimentalOptions, rotationDegrees: OrthogonalRotation, excluded: boolean, skipBlankPages: boolean, maxPixels: number, maxDimensionPx: number, explicitlyRequestedBw?: boolean, };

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
shippedBounds?: ContentDiagnosticRect, 
/**
 * Analysis-space extent that votes for matched page size: `shipped_bounds`
 * minus likely acquisition-edge, outer-frame, or loose-dust surplus (never
 * trims exported pixels). Absent when equal to `shipped_bounds` or unknown
 * (treat `shipped_bounds` as size-voting).
 */
sizeVotingBounds?: ContentDiagnosticRect, acceptedTrims?: Array<ContentAcceptedTrim>, protectedBlocks?: Array<ContentBlockEvidence>, };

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

export type DewarpMappingGrid = { columns: number, rows: number, outputOrigin: Point, outputWidth: number, outputHeight: number, outputToSource: Array<Point>, sourceToOutput: Array<Point>, };

export type DewarpOptions = { 
/**
 * Directrix points use source-rotated page coordinates: after the page's
 * orthogonal rotation, before region placement, deskew, dewarp, or crop.
 */
topCurve: Array<Point>, bottomCurve: Array<Point>, depth: number, };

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

export type ManualContentBoxes = { full?: NormalizedRect | null, left?: NormalizedRect | null, right?: NormalizedRect | null, };

/**
 * Manual mask overrides use ScanTailor's stable three-pass ordering:
 * ERASER1 (force binary), PAINTER2 (force picture), then ERASER3 and fill
 * zones (force binary). Array order therefore cannot change layer priority.
 */

export type ManualZones = { picture: Array<PictureZone>, fill: Array<NormalizedZonePolygon>, };

export type MarginsMm = { leftMm: number, topMm: number, rightMm: number, bottomMm: number, };

export type MatchedCanvasPolicy = "intrinsic" | "strict-maximum";

export type NativeErrorCode = "encrypted" | "needs-password" | "too-large" | "corrupt-xref" | "damaged-image" | "unsupported-filter" | "no-pages" | "invalid-request" | "io" | "timeout" | "panic" | "native-failure";

export type NormalizedRect = { xNormalized: number, yNormalized: number, widthNormalized: number, heightNormalized: number, rotationDegrees: OrthogonalRotation, };

export type NormalizedSplit = { xNormalized: number, rotationDegrees: OrthogonalRotation, };

export type NormalizedZonePoint = { xNormalized: number, yNormalized: number, };

export type NormalizedZonePolygon = { points: Array<NormalizedZonePoint>, rotationDegrees: OrthogonalRotation, };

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
 * One owned ribbon: base64 of packed little-endian u16 `(y, left, right)`
 * knots in strictly increasing `y`.
 */

export type OwnershipRibbon = { knots: string, };

export type PageAlignment = "top-left" | "top-center" | "top-right" | "center-left" | "center" | "center-right" | "bottom-left" | "bottom-center" | "bottom-right" | "ink";

export type PageHalf = "full" | "left" | "right";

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

export type PdfImagePlacement = { xPoints: number, yPoints: number, widthPoints: number, heightPoints: number, };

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

/**
 * What document reconciliation reads from one analyzed page. The browser
 * engine returns it beside the page's metadata, which does not carry it.
 */

export type ReconciliationCandidate = { cutterX: number | null, tier1Verdict: LayoutClassification, tier1Confidence: number, candidateCutterRatio: number | null, whitespaceScore: number, rotatedWidth: number, rotatedHeight: number, calibrationStrokeWidthPx: number | null, calibrationXHeightPx: number | null, reconciliationEligible: boolean, excluded: boolean, documentPrior: DocumentPrior | null, 
/**
 * What the first pass rests on. A whole-sheet fallback casts no vote.
 */
tier1Basis: LayoutDecisionBasis, };

export type ResolvedTextToneDiagnostics = { full?: TextToneDiagnostics | null, left?: TextToneDiagnostics | null, right?: TextToneDiagnostics | null, };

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
