import * as v from 'valibot';

import { SCAN_CLEANUP_PAGE_ROTATIONS } from '@contracts/scan-cleanup/domain';
import { SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON } from '@contracts/scan-cleanup/geometry';
import type { IScanCleanupSourceCleanupGeometry, TScanCleanupPrintLandmarkKind } from '@contracts/scan-cleanup/nativeProtocolV3';

/**
 * Trust-boundary codecs for the page plan's source-space cleanup geometry and
 * the facing-page print landmarks measured after it. Each bound mirrors the
 * native admission check, so a record TS accepts is one native accepts.
 */

export const SCAN_CLEANUP_PRINT_LANDMARK_KINDS = [
    'body-left',
    'body-right',
    'head-center',
] as const satisfies readonly TScanCleanupPrintLandmarkKind[];
export const SCAN_CLEANUP_SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION = 1;
export const SCAN_CLEANUP_SOURCE_CLEANUP_GEOMETRY_MAX_BYTES = 4096;
export const SCAN_CLEANUP_OWNERSHIP_MAX_RIBBONS = 32;
export const SCAN_CLEANUP_OWNERSHIP_MAX_KNOTS = 32;
/** The largest physical displacement a horizontal anchor may ask for. */
export const SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS = 14_400;
/** Native caps every reported landmark row count at this. */
export const SCAN_CLEANUP_PRINT_LANDMARK_MAX_ROWS = 4096;

const CUTTER_CERTIFICATIONS = ['kept', 'fold-collapsed', 'repaired'] as const satisfies readonly NonNullable<
    IScanCleanupSourceCleanupGeometry['leafBoundaries']
>['certification'][];
/** Native's tolerance on certified leaf boundaries. */
const LEAF_BOUNDARY_EPSILON = 1e-6;
const OWNERSHIP_UNIT = 0xffff;
const KNOT_BYTES = 6;
const BASE64_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
const BASE64_VALUES = new Map([...BASE64_ALPHABET].map((character, index) => [character, index] as const));
const MAX_RIBBON_BASE64_LENGTH = Math.ceil((SCAN_CLEANUP_OWNERSHIP_MAX_KNOTS * KNOT_BYTES) / 3) * 4;

const finite = v.pipe(v.number(), v.finite());
const inNormalizedBounds = (value: number) =>
    value >= -SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON && value <= 1 + SCAN_CLEANUP_NORMALIZED_BOUNDS_EPSILON;
const normalizedSchema = v.pipe(
    finite,
    v.check(inNormalizedBounds),
    // Values just outside the sheet are clipped, as native accepts them.
    v.transform((value) => Math.min(1, Math.max(0, value))),
);
const boundedCount = v.pipe(v.number(), v.safeInteger(), v.minValue(0), v.maxValue(SCAN_CLEANUP_PRINT_LANDMARK_MAX_ROWS));

export const SCAN_CLEANUP_SHEET_POINT_SCHEMA = v.strictObject({
    xNormalized: normalizedSchema,
    yNormalized: normalizedSchema,
});

export const SCAN_CLEANUP_PLACEMENT_ANCHOR_X_SCHEMA = v.message(
    v.strictObject({
        source: SCAN_CLEANUP_SHEET_POINT_SCHEMA,
        targetOffsetPoints: v.pipe(
            finite,
            v.minValue(-SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS),
            v.maxValue(SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS),
        ),
        landmark: v.picklist(SCAN_CLEANUP_PRINT_LANDMARK_KINDS),
    }),
    'invalid scan-cleanup horizontal placement anchor',
);

export const SCAN_CLEANUP_PRINT_LANDMARKS_SCHEMA = v.message(
    v.object({
        bodyLeft: v.exactOptional(SCAN_CLEANUP_SHEET_POINT_SCHEMA),
        bodyRight: v.exactOptional(SCAN_CLEANUP_SHEET_POINT_SCHEMA),
        headCenter: v.exactOptional(SCAN_CLEANUP_SHEET_POINT_SCHEMA),
        estimatedFrame: v.exactOptional(
            v.pipe(
                v.object({
                    leftXNormalized: normalizedSchema,
                    rightXNormalized: normalizedSchema,
                }),
                v.check((frame) => frame.leftXNormalized <= frame.rightXNormalized),
            ),
        ),
        bodyRows: boundedCount,
        leftSupport: boundedCount,
        rightSupport: boundedCount,
    }),
    'invalid scan-cleanup print landmarks',
);

function decodeBase64(encoded: string) {
    if (encoded.length === 0 || encoded.length % 4 !== 0) {
        return null;
    }
    const bytes: number[] = [];
    for (let start = 0; start < encoded.length; start += 4) {
        const chunk = encoded.slice(start, start + 4);
        const padding = chunk.endsWith('==') ? 2 : chunk.endsWith('=') ? 1 : 0;
        if (padding > 0 && start + 4 !== encoded.length) {
            return null;
        }
        let value = 0;
        for (let index = 0; index < 4; index += 1) {
            const digit = index >= 4 - padding ? 0 : BASE64_VALUES.get(chunk[index]!);
            if (digit === undefined) {
                return null;
            }
            value = value * 64 + digit;
        }
        bytes.push((value >> 16) & 0xff);
        if (padding < 2) {
            bytes.push((value >> 8) & 0xff);
        }
        if (padding < 1) {
            bytes.push(value & 0xff);
        }
    }
    return bytes;
}

/** One decoded ribbon knot, as fractions of the upright sheet. */
export interface IScanCleanupOwnershipKnot {
    yNormalized: number;
    leftNormalized: number;
    rightNormalized: number;
}

function decodeKnotWords(encoded: string) {
    const bytes = decodeBase64(encoded);
    if (bytes === null || bytes.length % KNOT_BYTES !== 0) {
        return null;
    }
    const count = bytes.length / KNOT_BYTES;
    if (count < 2 || count > SCAN_CLEANUP_OWNERSHIP_MAX_KNOTS) {
        return null;
    }
    const word = (offset: number) => bytes[offset]! | (bytes[offset + 1]! << 8);
    const knots = Array.from({ length: count }, (_, index) => ({
        y: word(index * KNOT_BYTES),
        left: word(index * KNOT_BYTES + 2),
        right: word(index * KNOT_BYTES + 4),
    }));
    if (knots.some((knot) => knot.left > knot.right) || knots.some((knot, index) => index > 0 && knots[index - 1]!.y >= knot.y)) {
        return null;
    }
    return knots;
}

/**
 * One ribbon's knots, or null when the ribbon breaks the packet's invariants:
 * valid base64, whole 6-byte knots, 2 to 32 of them, `left <= right` and
 * strictly increasing `y`.
 */
export function decodeScanCleanupOwnershipRibbon(encoded: string): IScanCleanupOwnershipKnot[] | null {
    return (
        decodeKnotWords(encoded)?.map((knot) => ({
            yNormalized: knot.y / OWNERSHIP_UNIT,
            leftNormalized: knot.left / OWNERSHIP_UNIT,
            rightNormalized: knot.right / OWNERSHIP_UNIT,
        })) ?? null
    );
}

function ribbonsAreValidAndOrdered(ribbons: ReadonlyArray<{ knots: string }>) {
    let previous: { y: number; left: number } | null = null;
    for (const ribbon of ribbons) {
        const first = decodeKnotWords(ribbon.knots)?.[0];
        if (first === undefined) {
            return false;
        }
        if (previous !== null && (previous.y > first.y || (previous.y === first.y && previous.left > first.left))) {
            return false;
        }
        previous = first;
    }
    return true;
}

const leafBoundarySchema = v.pipe(
    finite,
    v.check((value) => value >= -LEAF_BOUNDARY_EPSILON && value <= 1 + LEAF_BOUNDARY_EPSILON),
);

export const SCAN_CLEANUP_SOURCE_CLEANUP_GEOMETRY_SCHEMA = v.message(
    v.pipe(
        v.object({
            schemaVersion: v.literal(SCAN_CLEANUP_SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION),
            rotationDegrees: v.picklist(SCAN_CLEANUP_PAGE_ROTATIONS),
            gridWidthPx: v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(0xffff_ffff)),
            gridHeightPx: v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(0xffff_ffff)),
            leafBoundaries: v.exactOptional(
                v.pipe(
                    v.object({
                        leftEndXNormalized: leafBoundarySchema,
                        rightStartXNormalized: leafBoundarySchema,
                        certification: v.picklist(CUTTER_CERTIFICATIONS),
                    }),
                    v.check((boundaries) => boundaries.leftEndXNormalized <= boundaries.rightStartXNormalized),
                ),
            ),
            verticalOwnership: v.pipe(
                v.array(v.object({ knots: v.pipe(v.string(), v.maxLength(MAX_RIBBON_BASE64_LENGTH)) })),
                v.maxLength(SCAN_CLEANUP_OWNERSHIP_MAX_RIBBONS),
            ),
        }),
        v.check((geometry) => ribbonsAreValidAndOrdered(geometry.verticalOwnership)),
        v.check((geometry) => JSON.stringify(geometry).length <= SCAN_CLEANUP_SOURCE_CLEANUP_GEOMETRY_MAX_BYTES),
    ),
    'invalid scan-cleanup source cleanup geometry',
);

/**
 * Whether a validated record's certified leaf boundaries enclose the cut they
 * were sealed with. Native rejects boundaries without that cut.
 */
export function scanCleanupLeafBoundariesEncloseSplit(
    geometry: Pick<IScanCleanupSourceCleanupGeometry, 'leafBoundaries'>,
    automaticSplitXNormalized: number | undefined,
) {
    const boundaries = geometry.leafBoundaries;
    if (boundaries === undefined) {
        return true;
    }
    return (
        automaticSplitXNormalized !== undefined &&
        boundaries.leftEndXNormalized <= automaticSplitXNormalized + LEAF_BOUNDARY_EPSILON &&
        boundaries.rightStartXNormalized >= automaticSplitXNormalized - LEAF_BOUNDARY_EPSILON
    );
}
