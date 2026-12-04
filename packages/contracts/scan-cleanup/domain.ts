import * as v from 'valibot';
import type {
    ManualZones,
    NormalizedZonePoint,
    NormalizedZonePolygon,
    PictureZone,
    TextAxisHint,
} from '@contracts/scan-cleanup/nativeWire.generated';
import type {
    SCAN_CLEANUP_LAYOUT_BY_PAGE_SCHEMA,
    SCAN_CLEANUP_OPTIONS_SCHEMA,
    SCAN_CLEANUP_PAGE_OVERRIDE_SCHEMA,
} from '@contracts/scan-cleanup/ipcRequestCodecs';

export const SCAN_CLEANUP_PAGE_ROTATIONS = [0, 90, 180, 270] as const;
export type TScanCleanupPageRotation = (typeof SCAN_CLEANUP_PAGE_ROTATIONS)[number];

export const SCAN_CLEANUP_LAYOUT_CLASSIFICATIONS = ['single-uncut-page', 'page-with-offcut', 'two-page-spread'] as const;
export type TScanCleanupLayoutClassification = (typeof SCAN_CLEANUP_LAYOUT_CLASSIFICATIONS)[number];

const safeFiniteNumber = v.pipe(
    v.number(),
    v.finite(),
    v.check((value) => Math.abs(value) <= Number.MAX_SAFE_INTEGER),
);
const positiveFiniteNumber = v.pipe(safeFiniteNumber, v.minValue(Number.MIN_VALUE));
const cutterRatio = v.pipe(v.number(), v.finite(), v.minValue(0.2), v.maxValue(0.8));
const voteCount = v.pipe(v.number(), v.finite(), v.integer(), v.minValue(0), v.maxValue(Number.MAX_SAFE_INTEGER));

/**
 * Where a spread cohort's accepted cutters fall and where this page's nearest
 * anchors put its own. Only a cohort that passed the native gate carries it.
 */
const SCAN_CLEANUP_CUTTER_CORRIDOR_SCHEMA = v.pipe(
    v.strictObject({
        lowRatio: cutterRatio,
        highRatio: cutterRatio,
        expectedRatio: cutterRatio,
        anchorCount: v.pipe(voteCount, v.minValue(1)),
        consideredCount: voteCount,
    }),
    v.check(
        (value) =>
            value.lowRatio <= value.expectedRatio && value.expectedRatio <= value.highRatio && value.anchorCount <= value.consideredCount,
    ),
);

export const SCAN_CLEANUP_DOCUMENT_PRIOR_SCHEMA = v.message(
    v.pipe(
        v.strictObject({
            dominantLayout: v.picklist(SCAN_CLEANUP_LAYOUT_CLASSIFICATIONS),
            cutterRatioMedian: v.nullable(v.pipe(v.number(), v.finite(), v.minValue(0.2), v.maxValue(0.8))),
            clusterDims: v.strictObject({
                widthPx: positiveFiniteNumber,
                heightPx: positiveFiniteNumber,
            }),
            agreementStrength: v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1)),
            strokeWidthMedianPx: v.optional(positiveFiniteNumber),
            xHeightMedianPx: v.optional(positiveFiniteNumber),
            cutterCorridor: v.optional(SCAN_CLEANUP_CUTTER_CORRIDOR_SCHEMA),
        }),
        v.check((value) => value.dominantLayout !== 'two-page-spread' || value.cutterRatioMedian !== null),
        v.check((value) => value.cutterCorridor === undefined || value.dominantLayout === 'two-page-spread'),
    ),
    'invalid scan-cleanup document prior',
);

export type IScanCleanupDocumentPrior = v.InferOutput<typeof SCAN_CLEANUP_DOCUMENT_PRIOR_SCHEMA>;

/**
 * What a page's layout rests on. A fallback is not proof: detection looked for
 * a spread, could not verify one, and kept the whole sheet.
 */
export const SCAN_CLEANUP_LAYOUT_DECISION_BASES = [
    'local-evidence',
    'explicit-override',
    'cohort-reconciled',
    'abstention-fallback',
] as const;
export type TScanCleanupLayoutDecisionBasis = (typeof SCAN_CLEANUP_LAYOUT_DECISION_BASES)[number];

/**
 * A sheet kept whole although a strong same-geometry cohort expects a spread,
 * because no cut could be verified on its own pixels.
 */
export const SCAN_CLEANUP_COHORT_CONFLICT_SCHEMA = v.message(
    v.pipe(
        v.strictObject({
            expectedClassification: v.picklist(['single', 'spread'] as const),
            supportCount: voteCount,
            consideredCount: voteCount,
            reason: v.picklist(['no-safe-cutter', 'content-crosses-gutter', 'ambiguous-layout'] as const),
            verifiedSafeCutterRatio: v.optional(v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1))),
        }),
        v.check((value) => value.supportCount <= value.consideredCount),
    ),
    'invalid scan-cleanup cohort conflict',
);
export type IScanCleanupCohortConflict = v.InferOutput<typeof SCAN_CLEANUP_COHORT_CONFLICT_SCHEMA>;

/**
 * On a whole-sheet fallback only: the one half a verified clean cut leaves
 * holding content, the other being measured empty paper, and that cut as a
 * fraction of the sheet's width. Keeping the half anywhere else could slice
 * the content the cut was verified to clear.
 */
export const SCAN_CLEANUP_KEEP_HALF_SUGGESTION_SCHEMA = v.message(
    v.strictObject({
        side: v.picklist(['left', 'right'] as const),
        cutterRatio: v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1)),
    }),
    'invalid scan-cleanup keep-half suggestion',
);
export type IScanCleanupKeepHalfSuggestion = v.InferOutput<typeof SCAN_CLEANUP_KEEP_HALF_SUGGESTION_SCHEMA>;

export const SCAN_CLEANUP_LAYOUT_MODES = ['auto', 'force-single', 'force-two-page'] as const;
export type TScanCleanupLayoutMode = (typeof SCAN_CLEANUP_LAYOUT_MODES)[number];

export const SCAN_CLEANUP_OUTPUT_MODES = ['bw', 'mixed', 'grayscale', 'color'] as const;
export type TScanCleanupOutputMode = (typeof SCAN_CLEANUP_OUTPUT_MODES)[number];

export const SCAN_CLEANUP_OUTPUT_MODE_SETTINGS = ['auto', ...SCAN_CLEANUP_OUTPUT_MODES] as const;
export type TScanCleanupOutputModeSetting = (typeof SCAN_CLEANUP_OUTPUT_MODE_SETTINGS)[number];

export const SCAN_CLEANUP_OUTPUT_MODE_RECOMMENDATION_REASONS = [
    'blank',
    'color-chroma',
    'text-with-pictures',
    'continuous-tone',
    'bimodal-text',
    'uncertain-tonal',
] as const;
export type TScanCleanupOutputModeRecommendationReason = (typeof SCAN_CLEANUP_OUTPUT_MODE_RECOMMENDATION_REASONS)[number];

export const SCAN_CLEANUP_BINARIZATION_METHODS = ['auto', 'otsu', 'sauvola', 'wolf'] as const;
export type TScanCleanupBinarizationMethod = (typeof SCAN_CLEANUP_BINARIZATION_METHODS)[number];

export const SCAN_CLEANUP_DESPECKLE_LEVELS = ['off', 'cautious', 'normal', 'aggressive'] as const;
export type TScanCleanupDespeckleLevel = (typeof SCAN_CLEANUP_DESPECKLE_LEVELS)[number];

export const SCAN_CLEANUP_READING_ORDERS = ['ltr', 'rtl'] as const;
export type TScanCleanupReadingOrder = (typeof SCAN_CLEANUP_READING_ORDERS)[number];

export const SCAN_CLEANUP_PAGE_LAYOUT_OVERRIDES = ['auto', 'single', 'spread', 'keep-left', 'keep-right'] as const;
export type TScanCleanupPageLayoutOverride = (typeof SCAN_CLEANUP_PAGE_LAYOUT_OVERRIDES)[number];

export const SCAN_CLEANUP_OUTPUT_HALVES = ['full', 'left', 'right'] as const;
export type TScanCleanupOutputHalf = (typeof SCAN_CLEANUP_OUTPUT_HALVES)[number];

export const SCAN_CLEANUP_CANVAS_SCOPES = ['page', 'document'] as const;
export type TScanCleanupCanvasScope = (typeof SCAN_CLEANUP_CANVAS_SCOPES)[number];

export const SCAN_CLEANUP_CANVAS_POLICIES = ['intrinsic', 'strict-maximum'] as const;
export type TScanCleanupCanvasPolicy = (typeof SCAN_CLEANUP_CANVAS_POLICIES)[number];

export const SCAN_CLEANUP_TEXT_TONE_RULES = [
    'applied',
    'picture-evidence',
    'insufficient-text',
    'tonal-mass-outside-text',
    'already-dark',
] as const;
export type TScanCleanupTextToneRule = (typeof SCAN_CLEANUP_TEXT_TONE_RULES)[number];

export const SCAN_CLEANUP_CONTENT_TRIM_SIDES = ['left', 'top', 'right', 'bottom'] as const;
export type TScanCleanupContentTrimSide = (typeof SCAN_CLEANUP_CONTENT_TRIM_SIDES)[number];

export const SCAN_CLEANUP_PICTURE_ZONE_LAYERS = ['eraser1', 'painter2', 'eraser3'] as const;
export const SCAN_CLEANUP_SPREAD_BINARIZATION_DECISIONS = [
    'sharedJoint',
    'perLeafAnchorDrift',
    'perLeafRadiusDrift',
    'perLeafFaintInkDrift',
] as const;
export type TScanCleanupSpreadBinarizationDecision = (typeof SCAN_CLEANUP_SPREAD_BINARIZATION_DECISIONS)[number];
/**
 * The single source of truth every alignment validator, migration and picker
 * reads. `ink` is not a nine-way anchor: it asks each output to keep its
 * content where the source ink was, snapped across pages that agree.
 */
export const SCAN_CLEANUP_ALIGNMENTS = [
    'ink',
    'top-left',
    'top-center',
    'top-right',
    'center-left',
    'center',
    'center-right',
    'bottom-left',
    'bottom-center',
    'bottom-right',
] as const;
export type TScanCleanupPageAlignment = (typeof SCAN_CLEANUP_ALIGNMENTS)[number];
export type TScanCleanupPictureZoneLayer = (typeof SCAN_CLEANUP_PICTURE_ZONE_LAYERS)[number];

/**
 * What the renderer already knows about how each page will be cut, keyed by
 * page number. Matched page size is measured over the pages a run *produces*,
 * so a spread that becomes two half-sheet pages has to be measured as such, and
 * the only place that knows a page is a spread before it is rendered is the
 * detection the user has already watched run. Passing it to the preview and to
 * the run alike is what makes the two agree on one rectangle.
 */
export type TScanCleanupLayoutByPage = v.InferOutput<typeof SCAN_CLEANUP_LAYOUT_BY_PAGE_SCHEMA>;
export type TScanCleanupPageOutputMapping = Readonly<Record<string, readonly number[]>>;

export const SCAN_CLEANUP_MANUAL_SKEW_MIN_DEGREES = -15;
export const SCAN_CLEANUP_MANUAL_SKEW_MAX_DEGREES = 15;
export const SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MIN = 0.5;
export const SCAN_CLEANUP_AUTO_DEWARP_DEPTH_MAX = 4;

export type IScanCleanupTextAxis = TextAxisHint;

export type IScanCleanupPageOverride = v.InferOutput<typeof SCAN_CLEANUP_PAGE_OVERRIDE_SCHEMA>;

export type IScanCleanupNormalizedZonePoint = NormalizedZonePoint;
/** A polygon authored in normalized rotated-page coordinates. */
export type IScanCleanupNormalizedZonePolygon = NormalizedZonePolygon;
export type IScanCleanupPictureZone = PictureZone;
/** Picture layers apply in eraser1 → painter2 → eraser3 order; fill is binary. */
export type IScanCleanupManualZones = ManualZones;

export type TScanCleanupPageOverrides = Record<string, IScanCleanupPageOverride>;

/** Stable renderer/Electron options. Experimental native policy is Electron-internal. */
export type IScanCleanupOptions = v.InferOutput<typeof SCAN_CLEANUP_OPTIONS_SCHEMA>;
