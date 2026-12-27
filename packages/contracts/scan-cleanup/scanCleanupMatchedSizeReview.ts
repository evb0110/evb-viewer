import * as v from 'valibot';
import { requirePageNumber } from '@contracts/pageNumbers';
import { SCAN_CLEANUP_INPUT_MAX_ID_BYTES } from '@contracts/scan-cleanup/inputLimits';

/**
 * At most this many outputs are named, those that set the size first;
 * `totalCount` still counts every source page they come from.
 */
export const SCAN_CLEANUP_MATCHED_SIZE_REVIEW_MAX_ENTRIES = 64;

/**
 * An output whose crop exceeds the matched-size reference by this factor on
 * an axis has a material effect on the matched page size.
 */
export const SCAN_CLEANUP_MATCHED_SIZE_MATERIAL_RATIO = 1.2;

const positivePoints = v.pipe(v.number(), v.finite(), v.minValue(Number.MIN_VALUE), v.maxValue(Number.MAX_SAFE_INTEGER));
// Each native paper format pairs its signed i32 cohort key with its size in points.
const cohortIndex = v.pipe(v.number(), v.integer(), v.minValue(-2_147_483_648), v.maxValue(2_147_483_647));
const originalPaper = v.nullable(
    v.strictTuple([v.strictTuple([cohortIndex, cohortIndex]), v.strictTuple([positivePoints, positivePoints])]),
);
const count = v.pipe(v.number(), v.finite(), v.integer(), v.minValue(0), v.maxValue(Number.MAX_SAFE_INTEGER));
const boundedText = v.pipe(
    v.string(),
    v.check((value) => new TextEncoder().encode(value).byteLength <= SCAN_CLEANUP_INPUT_MAX_ID_BYTES),
);

/**
 * One output's material effect on the matched page size.
 *
 * - `sets-size`: its crop is the matched target on `axes`, well above the
 *   document's typical output.
 * - `oversized-peer`: it is also well above the typical output, beside the one
 *   that sets the size.
 * - `fitted-to-canvas`: it is outside the dominant output cohort and was kept
 *   from enlarging every other page; it is fitted down onto the matched canvas
 *   with all of its content.
 */
const SCAN_CLEANUP_MATCHED_SIZE_DRIVER_SCHEMA = v.strictObject({
    pageNumber: v.pipe(
        v.number(),
        v.integer(),
        v.minValue(1),
        v.maxValue(Number.MAX_SAFE_INTEGER),
        v.transform((value) => requirePageNumber(value)),
    ),
    half: v.picklist(['whole', 'left', 'right'] as const),
    widthPoints: positivePoints,
    heightPoints: positivePoints,
});

const SCAN_CLEANUP_MATCHED_SIZE_REVIEW_ENTRY_SCHEMA = v.strictObject({
    pageNumber: v.pipe(
        v.number(),
        v.integer(),
        v.minValue(1),
        v.maxValue(Number.MAX_SAFE_INTEGER),
        v.transform((value) => requirePageNumber(value)),
    ),
    half: v.picklist(['whole', 'left', 'right'] as const),
    axes: v.picklist(['width', 'height', 'both'] as const),
    role: v.picklist(['sets-size', 'oversized-peer', 'fitted-to-canvas'] as const),
    widthPoints: positivePoints,
    heightPoints: positivePoints,
});

/**
 * Which outputs cause the matched page size the planner chose, as the
 * planner that chose it reports it. It names the source pages a renderer can
 * send the user to; it is never derived from canvas dimensions alone.
 *
 * `identity` names the inputs it describes: a renderer accepts it only while
 * its own owner, document revision and matched-size signature are the same, so
 * a stale detection or preview can neither show nor clear a finding.
 * `settled` is false while automatic layouts are still provisional.
 */
export const SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA = v.pipe(
    v.strictObject({
        identity: v.strictObject({
            ownerId: boundedText,
            documentRevision: boundedText,
            matchedSizeSignature: boundedText,
        }),
        appliedPolicy: v.picklist(['cropped-matched', 'paper-matched'] as const),
        settled: v.boolean(),
        targetWidthPoints: positivePoints,
        targetHeightPoints: positivePoints,
        originalPapers: v.optional(v.strictTuple([originalPaper, originalPaper])),
        referenceWidthPoints: v.optional(positivePoints),
        referenceHeightPoints: v.optional(positivePoints),
        widthDriver: v.optional(SCAN_CLEANUP_MATCHED_SIZE_DRIVER_SCHEMA),
        heightDriver: v.optional(SCAN_CLEANUP_MATCHED_SIZE_DRIVER_SCHEMA),
        croppedMarginScale: v.optional(positivePoints),
        entries: v.pipe(v.array(SCAN_CLEANUP_MATCHED_SIZE_REVIEW_ENTRY_SCHEMA), v.maxLength(SCAN_CLEANUP_MATCHED_SIZE_REVIEW_MAX_ENTRIES)),
        totalCount: count,
    }),
    v.check(
        (value) => value.totalCount >= new Set(value.entries.map((entry) => entry.pageNumber)).size,
        'invalid scan-cleanup matched size review',
    ),
);

export type IScanCleanupMatchedSizeReview = v.InferOutput<typeof SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA>;
export type IScanCleanupMatchedSizeDriver = v.InferOutput<typeof SCAN_CLEANUP_MATCHED_SIZE_DRIVER_SCHEMA>;
export type IScanCleanupMatchedSizeReviewEntry = IScanCleanupMatchedSizeReview['entries'][number];
export type IScanCleanupMatchedSizeReviewIdentity = IScanCleanupMatchedSizeReview['identity'];
