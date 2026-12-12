import * as v from 'valibot';

import {
    SCAN_CLEANUP_INPUT_MAX_ID_BYTES,
    SCAN_CLEANUP_INPUT_MAX_PAGE_NUMBER,
    SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS,
} from '@contracts/scan-cleanup/inputLimits';
import { SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS } from '@contracts/scan-cleanup/sourceCleanupGeometryCodecs';

const finite = v.pipe(v.number(), v.finite());
const normalized = v.pipe(finite, v.minValue(0), v.maxValue(1));
// Ink tops are fractions of the reference sheet height. A sheet taller than the
// reference measures past 1; only the anchors placed from them are canvas
// fractions bounded by 1.
const referenceFraction = v.pipe(finite, v.minValue(0));
const boundedIdentity = v.pipe(
    v.string(),
    v.minLength(1),
    v.maxLength(SCAN_CLEANUP_INPUT_MAX_ID_BYTES),
    v.check(
        (value) =>
            value.trim().length > 0 &&
            !value.includes('\0') &&
            new TextEncoder().encode(value).byteLength <= SCAN_CLEANUP_INPUT_MAX_ID_BYTES,
    ),
);
const identitySchema = v.strictObject({
    documentRevision: boundedIdentity,
    detectionSignature: boundedIdentity,
    calibrationSignature: boundedIdentity,
});
const clusterSchema = v.pipe(
    v.strictObject({
        startNormalized: referenceFraction,
        endNormalized: referenceFraction,
        valueNormalized: referenceFraction,
        size: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    }),
    v.check(
        (cluster) =>
            cluster.endNormalized >= cluster.startNormalized &&
            cluster.valueNormalized >= cluster.startNormalized &&
            cluster.valueNormalized <= cluster.endNormalized,
    ),
);
/** Print frames a side and paper cohort may keep: the winner and its runner-up. */
export const SCAN_CLEANUP_PRINT_FRAME_MAX_CANDIDATES_PER_COHORT = 2;
const physicalPoints = v.pipe(finite, v.minValue(0), v.maxValue(SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS));
const signedOffsetPoints = v.pipe(
    finite,
    v.minValue(-SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS),
    v.maxValue(SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS),
);
const supportCount = v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS));
const frameLandmarkEntries = {
    /** Median position from the leaf's own left edge. */
    leafXPoints: physicalPoints,
    /** Median signed distance from the frame's center. */
    offsetPoints: signedOffsetPoints,
    /** Distinct sheets whose landmark agreed. */
    support: supportCount,
    /** Width of the agreeing window. */
    spreadPoints: physicalPoints,
};
const frameLandmarkSchema = v.strictObject(frameLandmarkEntries);
const printFrameSchema = v.pipe(
    v.strictObject({
        half: v.picklist(['left', 'right'] as const),
        paperWidthPoints: v.pipe(physicalPoints, v.minValue(Number.MIN_VALUE)),
        paperHeightPoints: v.pipe(physicalPoints, v.minValue(Number.MIN_VALUE)),
        widthPoints: v.pipe(physicalPoints, v.minValue(Number.MIN_VALUE)),
        bodyLeft: v.exactOptional(frameLandmarkSchema),
        bodyRight: v.exactOptional(frameLandmarkSchema),
        headCenter: v.exactOptional(
            v.strictObject({
                ...frameLandmarkEntries,
                /** Median head height below the sheet's top edge. */
                yPoints: physicalPoints,
            }),
        ),
        /** The sampled source pages the frame was fitted from, in source order. */
        pageNumbers: v.pipe(
            v.array(v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(SCAN_CLEANUP_INPUT_MAX_PAGE_NUMBER))),
            v.minLength(1),
            v.maxLength(SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS),
            v.check((pages) => pages.every((page, index) => index === 0 || page > pages[index - 1]!)),
        ),
    }),
    v.check(
        (frame) =>
            (frame.bodyLeft !== undefined || frame.bodyRight !== undefined) &&
            (frame.bodyLeft === undefined ||
                frame.bodyRight === undefined ||
                frame.bodyLeft.offsetPoints <= frame.bodyRight.offsetPoints) &&
            [frame.bodyLeft, frame.bodyRight, frame.headCenter].every(
                (landmark) => landmark === undefined || landmark.support <= frame.pageNumbers.length,
            ),
    ),
);
const printFramesSchema = v.pipe(
    v.array(printFrameSchema),
    v.maxLength(SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS),
    // Every frame membership comes out of one bounded sample budget, and a
    // side's paper cohort keeps at most its winner and runner-up.
    v.check(
        (frames) =>
            frames.reduce((count, frame) => count + frame.pageNumbers.length, 0) <= SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS,
    ),
    v.check((frames) => {
        const counts = new Map<string, number>();
        for (const frame of frames) {
            const key = `${frame.half}:${String(frame.paperWidthPoints)}:${String(frame.paperHeightPoints)}`;
            counts.set(key, (counts.get(key) ?? 0) + 1);
        }
        return [...counts.values()].every((count) => count <= SCAN_CLEANUP_PRINT_FRAME_MAX_CANDIDATES_PER_COHORT);
    }),
    v.readonly(),
);
/**
 * Version 1 is the vertical-only calibration; version 2 adds the book's
 * per-side print frames for horizontal `ink` placement.
 */
export const SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_SCHEMA = v.message(
    v.object({
        schemaVersion: v.picklist([1, 2] as const),
        sampleCount: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
        referenceHeightPoints: v.pipe(finite, v.minValue(0)),
        toleranceNormalized: normalized,
        topEdgeNormalized: referenceFraction,
        identity: identitySchema,
        clusters: v.pipe(v.array(clusterSchema), v.maxLength(SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS), v.readonly()),
        printFrames: v.exactOptional(printFramesSchema),
    }),
    'invalid scan-cleanup placement anchor summary',
);

export type IScanCleanupPlacementAnchorSummary = v.InferOutput<typeof SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_SCHEMA>;
export type IScanCleanupPrintFrame = v.InferOutput<typeof printFrameSchema>;
