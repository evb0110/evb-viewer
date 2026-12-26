import type {
    AnalysisOutputMetadata,
    CleanupMetadata,
    CleanupOptions,
    FoldBandUnmeasuredReason,
    LosslessPlacement,
    OutputModeDiagnostics,
    PageResultMetadata,
    PlacementAnchor,
    PlacementAnchorX,
    PrintLandmarkKind,
    PrintLandmarks,
    SheetPoint,
    SourceCleanupGeometry,
    SplitDiagnostics,
    SubPageStage,
} from '@contracts/scan-cleanup/nativeWire.generated';
import * as v from 'valibot';
import { requirePageNumber } from '@contracts/pageNumbers';
import { SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES } from '@contracts/scan-cleanup/inputLimits';

export const SCAN_CLEANUP_NATIVE_PROTOCOL_VERSION = 3 as const;

export const SCAN_CLEANUP_SUB_PAGE_STAGES = [
    'decode',
    'background',
    'analyze',
    'deskew',
    'render',
    'encode',
] as const satisfies readonly SubPageStage[];

export type TScanCleanupSubPageStage = SubPageStage;

/**
 * Where `ink` places one leaf: a vertical ink-top fraction, a horizontal print
 * frame landmark, or both. The wire codecs require at least one axis.
 */
export type IScanCleanupPlacementAnchor = PlacementAnchor;
export type IScanCleanupPlacementAnchorX = PlacementAnchorX;
export type TScanCleanupPrintLandmarkKind = PrintLandmarkKind;
export type IScanCleanupPrintLandmarks = PrintLandmarks;
export type IScanCleanupSheetPoint = SheetPoint;
export type IScanCleanupSourceCleanupGeometry = SourceCleanupGeometry;

export type INativeScanCleanupOptionsV3 = CleanupOptions;
export type INativeScanCleanupPdfPlacementV3 = LosslessPlacement;
export type INativeScanCleanupOutputMetadataV3 = CleanupMetadata;
export type INativeScanCleanupAnalysisOutputV3 = AnalysisOutputMetadata;
export type INativeScanCleanupSplitDiagnosticsV3 = SplitDiagnostics;
export type INativeScanCleanupPageMetadataV3 = PageResultMetadata;

const FOLD_BAND_UNMEASURED_REASONS = [
    'not-applicable',
    'no-fold-evidence',
    'fold-evidence-unquantified',
    'cutter-invalidated',
    'measurement-unavailable',
] as const satisfies readonly FoldBandUnmeasuredReason[];

const foldBandNumber = v.pipe(v.number(), v.finite(), v.minValue(0));
const foldBandSchema = v.variant('status', [
    v.pipe(
        v.strictObject({
            status: v.literal('measured'),
            leftXPx: foldBandNumber,
            rightXPx: foldBandNumber,
        }),
        v.check((value) => value.rightXPx >= value.leftXPx),
    ),
    v.strictObject({
        status: v.literal('unmeasured'),
        reason: v.picklist(FOLD_BAND_UNMEASURED_REASONS),
        nominalHalfWidthPx: foldBandNumber,
    }),
]);

const finiteNumber = v.pipe(v.number(), v.finite());
const nonNegativeInteger = (message: string) => v.message(v.pipe(finiteNumber, v.integer(), v.minValue(0)), message);

export const NATIVE_SCAN_CLEANUP_SPLIT_DIAGNOSTICS_SCHEMA = v.strictObject({
    foldBand: foldBandSchema,
    analysisDpi: finiteNumber,
    deskewAngleDegrees: finiteNumber,
    deskewConfidence: finiteNumber,
    cutterSlope: finiteNumber,
    leftDeskewAngleDegrees: finiteNumber,
    rightDeskewAngleDegrees: finiteNumber,
    leftDeskewConfidence: finiteNumber,
    rightDeskewConfidence: finiteNumber,
    whitespaceX: finiteNumber,
    foldX: finiteNumber,
    decisionX: finiteNumber,
    whitespaceScore: finiteNumber,
    bilateralScore: finiteNumber,
    leftPageScore: finiteNumber,
    rightPageScore: finiteNumber,
    leftContentScore: finiteNumber,
    rightContentScore: finiteNumber,
    leftSurfaceScore: finiteNumber,
    rightSurfaceScore: finiteNumber,
    leftInkPixels: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    rightInkPixels: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    leftOuterMarginScore: finiteNumber,
    rightOuterMarginScore: finiteNumber,
    outerMarginScore: finiteNumber,
    gutterScore: finiteNumber,
    agreementScore: finiteNumber,
    foldScore: finiteNumber,
    gutterDarknessScore: finiteNumber,
    softGutterScore: finiteNumber,
    softGutterCoverage: finiteNumber,
    softGutterContinuity: finiteNumber,
    softGutterMeanDepression: finiteNumber,
    sparseGutterScore: finiteNumber,
    sparseGutterCoverage: v.message(finiteNumber, 'must be finite'),
    sparseGutterContinuity: finiteNumber,
    sparseGutterMeanDepression: finiteNumber,
    aspectRatio: finiteNumber,
    aspectSpreadScore: finiteNumber,
    aspectSingleScore: finiteNumber,
    independentSpreadCues: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    offcutBoundaryScore: finiteNumber,
    offcutEmptyScore: finiteNumber,
    offcutPopulatedScore: finiteNumber,
    offcutWidthScore: finiteNumber,
    offcutNoTextRowsScore: finiteNumber,
    alternativeProduct: finiteNumber,
    evidenceProduct: finiteNumber,
    whitespaceGatePassed: v.boolean(),
    centralPositionGatePassed: v.boolean(),
    bilateralGatePassed: v.boolean(),
    outerMarginGatePassed: v.boolean(),
    gutterGatePassed: v.boolean(),
    independentGutterGatePassed: v.boolean(),
    aspectSupportGatePassed: v.boolean(),
    evidenceAgreementGatePassed: v.boolean(),
    outerMarginRecovery: v.boolean(),
    outerMarginWeakEdge: v.nullable(v.picklist(['left', 'right'])),
    sparseSpreadRecovered: v.boolean(),
    abstained: v.boolean(),
});

const pageNumber = v.pipe(
    finiteNumber,
    v.integer(),
    v.minValue(1),
    v.maxValue(Number.MAX_SAFE_INTEGER),
    v.transform((value) => requirePageNumber(value)),
);

const outputModeDiagnosticNumber = finiteNumber;
const outputModeDiagnostics = v.message(
    v.strictObject({
        rule: v.picklist([
            'blank',
            'color-text-with-pictures',
            'color',
            'text-with-pictures',
            'picture',
            'sparse-text',
            'continuous-tone',
            'confident-text',
            'dense-text',
            'strong-single-line-text',
            'spatial-tone',
            'bilevel-fidelity',
            'mixed-ownership-veto',
            'uncertain-fallback',
        ] as const),
        fallbackUsed: v.boolean(),
        analysisWidth: nonNegativeInteger('Invalid evb-scan-cleanup output mode diagnostics'),
        analysisHeight: nonNegativeInteger('Invalid evb-scan-cleanup output mode diagnostics'),
        otsuThreshold: nonNegativeInteger('Invalid evb-scan-cleanup output mode diagnostics'),
        darkMean: outputModeDiagnosticNumber,
        lightMean: outputModeDiagnosticNumber,
        midtoneLower: outputModeDiagnosticNumber,
        midtoneUpper: outputModeDiagnosticNumber,
        p01: outputModeDiagnosticNumber,
        p50: outputModeDiagnosticNumber,
        p99: outputModeDiagnosticNumber,
        bimodality: outputModeDiagnosticNumber,
        midtoneFraction: outputModeDiagnosticNumber,
        relativeMidtoneFraction: outputModeDiagnosticNumber,
        modeDistance: outputModeDiagnosticNumber,
        inkFraction: outputModeDiagnosticNumber,
        edgeFraction: outputModeDiagnosticNumber,
        robustLuminanceRange: outputModeDiagnosticNumber,
        coloredFraction: outputModeDiagnosticNumber,
        largestColorComponentPixels: nonNegativeInteger('Invalid evb-scan-cleanup output mode diagnostics'),
        meanSaturation: outputModeDiagnosticNumber,
        pictureFraction: outputModeDiagnosticNumber,
        textLineCount: nonNegativeInteger('Invalid evb-scan-cleanup output mode diagnostics'),
        significantColor: v.boolean(),
        significantPicture: v.boolean(),
        pictureGateMargin: outputModeDiagnosticNumber,
        tonalMidtoneGateMargin: outputModeDiagnosticNumber,
        strongBimodalityGateMargin: outputModeDiagnosticNumber,
        confidentTextBimodalityMargin: outputModeDiagnosticNumber,
        confidentTextModeDistanceMargin: outputModeDiagnosticNumber,
        confidentTextMidtoneMargin: outputModeDiagnosticNumber,
        denseTextLineMargin: outputModeDiagnosticNumber,
        denseTextBimodalityMargin: outputModeDiagnosticNumber,
        denseTextModeDistanceMargin: outputModeDiagnosticNumber,
        denseTextMidtoneMargin: outputModeDiagnosticNumber,
        outsideTonalFraction: outputModeDiagnosticNumber,
        outsideTonalLargestComponentFraction: outputModeDiagnosticNumber,
        outsideTonalLargestComponentWidthFraction: outputModeDiagnosticNumber,
        outsideTonalLargestComponentHeightFraction: outputModeDiagnosticNumber,
        coherentOutsideTonalRegion: v.boolean(),
        destructiveModeTonalVeto: v.boolean(),
        protectedTextBlockCount: nonNegativeInteger('Invalid evb-scan-cleanup output mode diagnostics'),
        protectedTextBlockPictureOverlapPixels: nonNegativeInteger('Invalid evb-scan-cleanup output mode diagnostics'),
        protectedTextBlockPictureOverlapFraction: outputModeDiagnosticNumber,
        mixedOwnershipIndependentPictureEvidence: v.boolean(),
        mixedOwnershipVeto: v.boolean(),
        sourceDpi: v.pipe(finiteNumber, v.minValue(0)),
        analysisDpi: v.pipe(finiteNumber, v.minValue(0)),
        calibratedSourceStrokeWidthPx: v.pipe(finiteNumber, v.minValue(0)),
        calibratedSourceXHeightPx: v.pipe(finiteNumber, v.minValue(0)),
        softEdgeToInkRatio: v.pipe(finiteNumber, v.minValue(0)),
        bilevelFidelityVeto: v.boolean(),
    }),
    'Invalid evb-scan-cleanup output mode diagnostics',
);
export const NATIVE_SCAN_CLEANUP_OUTPUT_MODE_DIAGNOSTICS_SCHEMA = outputModeDiagnostics;

export const SCAN_CLEANUP_WARNING_EVENT_CODES = [
    // Native render metadata producers.
    'matched-canvas-content-fitted',
    'matched-canvas-margins-reduced',
    'matched-canvas-margins-unavailable',
    'matched-canvas-paper-downscaled',
    'matched-canvas-optical-centering-fallback',
    'matched-canvas-intrinsic-overflow',
    'matched-canvas-spread-headroom-trimmed',
    'matched-canvas-fold-columns-discarded',
    'render-dpi-limited',
    // Lossless document assembly producers.
    'matched-canvas-content-fitted-pages',
    'matched-canvas-dropped',
    'matched-canvas-geometry-unmeasured',
    'matched-canvas-pages-resampled',
    'matched-canvas-pages-scaled-in-place',
    'matched-canvas-document-dpi-normalized',
    'matched-canvas-page-dpi-capped',
] as const;

export type TScanCleanupWarningEventCode = (typeof SCAN_CLEANUP_WARNING_EVENT_CODES)[number];

/** One output's placement cannot report more conditions than the matrix holds. */
export const MAX_SCAN_CLEANUP_WARNING_EVENTS = 32;
const MAX_SCAN_CLEANUP_WARNING_EVENT_DETAIL_LENGTH = 512;
const MAX_SCAN_CLEANUP_WARNING_EVENT_EXTENT = 1_000_000;
const MAX_SCAN_CLEANUP_WARNING_EVENT_DPI = 100_000;
const MAX_SCAN_CLEANUP_WARNING_EVENT_DPI_THOUSANDTHS = MAX_SCAN_CLEANUP_WARNING_EVENT_DPI * 1_000;
const MAX_SCAN_CLEANUP_WARNING_EVENT_SCALE_PERCENT_TENTHS = 10_000;

const warningEventMessage = 'Invalid evb-scan-cleanup warning event';
const warningEventCode = <const TCode extends TScanCleanupWarningEventCode>(code: TCode) => v.message(v.literal(code), warningEventMessage);
const warningEventUnit = v.message(v.picklist(['px', 'pt'] as const), warningEventMessage);
const warningEventExtent = v.message(
    v.pipe(finiteNumber, v.minValue(0), v.maxValue(MAX_SCAN_CLEANUP_WARNING_EVENT_EXTENT)),
    warningEventMessage,
);
const warningEventCount = v.message(
    v.pipe(finiteNumber, v.integer(), v.minValue(0), v.maxValue(MAX_SCAN_CLEANUP_WARNING_EVENT_EXTENT)),
    warningEventMessage,
);
const warningEventDpi = v.message(
    v.pipe(finiteNumber, v.minValue(Number.MIN_VALUE), v.maxValue(MAX_SCAN_CLEANUP_WARNING_EVENT_DPI)),
    warningEventMessage,
);
const warningEventDpiThousandths = v.message(
    v.pipe(finiteNumber, v.integer(), v.minValue(1), v.maxValue(MAX_SCAN_CLEANUP_WARNING_EVENT_DPI_THOUSANDTHS)),
    warningEventMessage,
);
const warningEventScalePercentTenths = v.message(
    v.pipe(finiteNumber, v.integer(), v.minValue(0), v.maxValue(MAX_SCAN_CLEANUP_WARNING_EVENT_SCALE_PERCENT_TENTHS)),
    warningEventMessage,
);
const warningEventPageNumber = v.message(pageNumber, warningEventMessage);
const warningEventPages = v.message(
    v.pipe(
        v.array(warningEventPageNumber),
        v.check((value) => value.length > 0 && value.length <= SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES && new Set(value).size === value.length),
    ),
    warningEventMessage,
);
const warningEventDetail = v.message(v.pipe(v.string(), v.maxLength(MAX_SCAN_CLEANUP_WARNING_EVENT_DETAIL_LENGTH)), warningEventMessage);
const pixelExtentsAreWhole = (unit: 'px' | 'pt', extents: ReadonlyArray<number | undefined>) =>
    unit !== 'px' || extents.every((extent) => extent === undefined || Number.isSafeInteger(extent));
const rectangleIsWholeOrAbsent = (width?: number, height?: number) => (width === undefined) === (height === undefined);

const contentFitted = v.message(
    v.pipe(
        v.strictObject({
            code: warningEventCode('matched-canvas-content-fitted'),
            unit: warningEventUnit,
            contentWidth: warningEventExtent,
            contentHeight: warningEventExtent,
            innerWidth: warningEventExtent,
            innerHeight: warningEventExtent,
            documentCanvasWidth: v.optional(warningEventExtent),
            documentCanvasHeight: v.optional(warningEventExtent),
            scalePercentTenths: v.optional(warningEventScalePercentTenths),
        }),
        v.check(
            (value) =>
                pixelExtentsAreWhole(value.unit, [
                    value.contentWidth,
                    value.contentHeight,
                    value.innerWidth,
                    value.innerHeight,
                    value.documentCanvasWidth,
                    value.documentCanvasHeight,
                ]) && rectangleIsWholeOrAbsent(value.documentCanvasWidth, value.documentCanvasHeight),
        ),
    ),
    warningEventMessage,
);
const paperDownscaled = v.message(
    v.pipe(
        v.strictObject({
            code: warningEventCode('matched-canvas-paper-downscaled'),
            unit: warningEventUnit,
            scalePercentTenths: warningEventScalePercentTenths,
            documentCanvasWidth: warningEventExtent,
            documentCanvasHeight: warningEventExtent,
            paperWidth: v.optional(warningEventExtent),
            paperHeight: v.optional(warningEventExtent),
        }),
        v.check(
            (value) =>
                pixelExtentsAreWhole(value.unit, [
                    value.documentCanvasWidth,
                    value.documentCanvasHeight,
                    value.paperWidth,
                    value.paperHeight,
                ]) && rectangleIsWholeOrAbsent(value.paperWidth, value.paperHeight),
        ),
    ),
    warningEventMessage,
);
const pageDpiCapped = v.message(
    v.strictObject({
        code: warningEventCode('matched-canvas-page-dpi-capped'),
        pageNumber: warningEventPageNumber,
        appliedDpiThousandths: warningEventDpiThousandths,
        requestedDpiThousandths: warningEventDpiThousandths,
    }),
    warningEventMessage,
);
export const SCAN_CLEANUP_WARNING_EVENT_SCHEMA = v.message(
    v.union([
        contentFitted,
        v.message(
            v.strictObject({
                code: warningEventCode('matched-canvas-content-fitted-pages'),
                pages: warningEventPages,
            }),
            warningEventMessage,
        ),
        v.message(v.strictObject({ code: warningEventCode('matched-canvas-margins-reduced') }), warningEventMessage),
        v.message(v.strictObject({ code: warningEventCode('matched-canvas-margins-unavailable') }), warningEventMessage),
        paperDownscaled,
        v.message(v.strictObject({ code: warningEventCode('matched-canvas-optical-centering-fallback') }), warningEventMessage),
        v.message(
            v.strictObject({
                code: warningEventCode('matched-canvas-intrinsic-overflow'),
                leftPx: warningEventCount,
                rightPx: warningEventCount,
            }),
            warningEventMessage,
        ),
        v.message(
            v.strictObject({
                code: warningEventCode('matched-canvas-spread-headroom-trimmed'),
                topPx: warningEventCount,
            }),
            warningEventMessage,
        ),
        v.message(
            v.strictObject({
                code: warningEventCode('matched-canvas-fold-columns-discarded'),
                leftColumns: warningEventCount,
                rightColumns: warningEventCount,
            }),
            warningEventMessage,
        ),
        v.message(v.strictObject({ code: warningEventCode('matched-canvas-dropped') }), warningEventMessage),
        v.message(
            v.strictObject({
                code: warningEventCode('matched-canvas-geometry-unmeasured'),
                detail: warningEventDetail,
            }),
            warningEventMessage,
        ),
        v.message(
            v.strictObject({
                code: warningEventCode('matched-canvas-pages-resampled'),
                pages: warningEventPages,
            }),
            warningEventMessage,
        ),
        v.message(
            v.strictObject({
                code: warningEventCode('matched-canvas-pages-scaled-in-place'),
                pages: warningEventPages,
            }),
            warningEventMessage,
        ),
        v.message(
            v.strictObject({
                code: warningEventCode('matched-canvas-document-dpi-normalized'),
                canvasDpi: warningEventDpi,
                finestPageDpi: warningEventDpi,
            }),
            warningEventMessage,
        ),
        pageDpiCapped,
        v.message(
            v.strictObject({
                code: warningEventCode('render-dpi-limited'),
                appliedDpiThousandths: warningEventDpiThousandths,
                requestedDpiThousandths: warningEventDpiThousandths,
            }),
            warningEventMessage,
        ),
    ]),
    warningEventMessage,
);

export const SCAN_CLEANUP_WARNING_EVENTS_SCHEMA = v.message(
    v.pipe(
        v.array(SCAN_CLEANUP_WARNING_EVENT_SCHEMA),
        v.check((value) => value.length <= MAX_SCAN_CLEANUP_WARNING_EVENTS),
    ),
    'evb-scan-cleanup warning events exceed the protocol limit',
);

export type TScanCleanupWarningEvent = v.InferOutput<typeof SCAN_CLEANUP_WARNING_EVENT_SCHEMA>;

type TSameCodes<TCatalog extends string, TCarried extends string> = [TCatalog] extends [TCarried]
    ? [TCarried] extends [TCatalog]
        ? true
        : never
    : never;
type TSameShape<TLeft, TRight> = [TLeft] extends [TRight] ? ([TRight] extends [TLeft] ? true : never) : never;
type TAssertContractTrue<TCheck, _TProof extends TCheck> = _TProof;
export type TNativeProtocolV3ContractProofs = [
    TAssertContractTrue<TSameCodes<TScanCleanupWarningEventCode, TScanCleanupWarningEvent['code']>, true>,
    TAssertContractTrue<TSameShape<v.InferOutput<typeof outputModeDiagnostics>, OutputModeDiagnostics>, true>,
    TAssertContractTrue<TSameCodes<(typeof SCAN_CLEANUP_SUB_PAGE_STAGES)[number], SubPageStage>, true>,
    TAssertContractTrue<TSameShape<v.InferOutput<typeof NATIVE_SCAN_CLEANUP_SPLIT_DIAGNOSTICS_SCHEMA>, SplitDiagnostics>, true>,
];
