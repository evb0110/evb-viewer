import type { IScanCleanupOptions, IScanCleanupPageOverride } from '@contracts/scan-cleanup/domain';
import {
    attachScanCleanupPageOverrideDefaults,
    getScanCleanupPageOverride,
    getScanCleanupPageOverrideDefaults,
} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { requirePageNumber } from '@contracts/pageNumbers';

/**
 * The page-plan recipe detection evidence was measured with. Bumped when the
 * engine starts publishing evidence that older plans lack, so stale automatic
 * crops, cuts and source geometry are measured again: 2 adds source cleanup
 * geometry, certified cuts and print landmarks.
 */
export const SCAN_CLEANUP_PAGE_PLAN_RECIPE_EPOCH = 2;

/**
 * The print-frame calibration recipe. Bumped when horizontal `ink` placement
 * changes. Version 2 groups compatible paper and fits width and edges together.
 */
export const SCAN_CLEANUP_PRINT_FRAME_EPOCH = 2;

function pageOverrideSignature(override: IScanCleanupPageOverride) {
    return {
        layoutOverride: override.layoutOverride,
        rotationDegrees: override.rotationDegrees,
        manualSplit: override.manualSplit,
        manualSkewDegrees: override.manualSkewDegrees,
        manualZones: override.manualZones ?? {
            picture: [],
            fill: [],
        },
    };
}

function placementAnchorCalibrationOverrideSignature(override: IScanCleanupPageOverride) {
    return {
        excluded: override.excluded,
        manualContentBoxes: override.manualContentBoxes ?? {},
        placementOverrides: override.placementOverrides ?? {},
    };
}

function scanCleanupSignatureToken(value: string) {
    let hash = 0xcbf29ce484222325n;
    for (let index = 0; index < value.length; index += 1) {
        hash ^= BigInt(value.charCodeAt(index));
        hash = BigInt.asUintN(64, hash * 0x100000001b3n);
    }
    return hash.toString(16).padStart(16, '0');
}

/** Identifies the settings and page edits that detection evidence depends on. */
export function createScanCleanupDetectionSignature(options: IScanCleanupOptions) {
    attachScanCleanupPageOverrideDefaults(options.pageOverrides, options.pageOverrideDefaults, options.marginsMm);
    const defaults = getScanCleanupPageOverrideDefaults(options.pageOverrides);
    const defaultSignature = JSON.stringify(pageOverrideSignature(defaults));
    const pageOverrides = Object.keys(options.pageOverrides)
        .map((pageKey) => {
            const signature = JSON.stringify(
                pageOverrideSignature(getScanCleanupPageOverride(options.pageOverrides, requirePageNumber(Number(pageKey)))),
            );
            return signature === defaultSignature ? null : [pageKey, signature];
        })
        .filter((entry): entry is [string, string] => entry !== null)
        .sort(([left], [right]) => left.localeCompare(right));
    const lossless = options.preserveOriginalQuality === true;
    return scanCleanupSignatureToken(
        JSON.stringify({
            pagePlanRecipeEpoch: SCAN_CLEANUP_PAGE_PLAN_RECIPE_EPOCH,
            document: {
                layoutMode: options.layoutMode,
                preserveOriginalQuality: lossless,
                crop: options.crop,
                marginsMm: options.marginsMm,
                normalizeIllumination: !lossless && (options.normalizeIllumination ?? true),
                autoDewarp: !lossless && (options.autoDewarp ?? false),
                autoDewarpDepth: options.autoDewarpDepth,
                pageOverrideDefaults: pageOverrideSignature(defaults),
            },
            pageOverrides,
        }),
    );
}

/** Identifies the inputs that change document-wide ink placement calibration. */
export function createScanCleanupPlacementAnchorCalibrationSignature(options: IScanCleanupOptions) {
    attachScanCleanupPageOverrideDefaults(options.pageOverrides, options.pageOverrideDefaults, options.marginsMm);
    const defaults = getScanCleanupPageOverrideDefaults(options.pageOverrides);
    const defaultSignature = JSON.stringify(placementAnchorCalibrationOverrideSignature(defaults));
    const pageOverrides = Object.keys(options.pageOverrides)
        .map((pageKey) => {
            const signature = JSON.stringify(
                placementAnchorCalibrationOverrideSignature(
                    getScanCleanupPageOverride(options.pageOverrides, requirePageNumber(Number(pageKey))),
                ),
            );
            return signature === defaultSignature ? null : [pageKey, signature];
        })
        .filter((entry): entry is [string, string] => entry !== null)
        .sort(([left], [right]) => Number(left) - Number(right));
    return scanCleanupSignatureToken(
        JSON.stringify({
            printFrameEpoch: SCAN_CLEANUP_PRINT_FRAME_EPOCH,
            matchPageSize: options.matchPageSize,
            pageAlignment: options.pageAlignment,
            // Horizontal placement applies only to cropped outputs.
            crop: options.crop,
            defaults: placementAnchorCalibrationOverrideSignature(defaults),
            pageOverrides,
        }),
    );
}

function matchedSizeOverrideSignature(override: IScanCleanupPageOverride) {
    return {
        excluded: override.excluded,
        manualContentBoxes: override.manualContentBoxes ?? {},
        marginsMm: override.marginsMm ?? null,
        outputModeOverride: override.outputModeOverride ?? null,
    };
}

/**
 * Identifies the settings and page edits the matched page size depends on:
 * the detection evidence, plus inclusion, manual crops, per-page margins and
 * the matching policy. A matched-size review names this signature so a
 * renderer can drop one measured under other settings.
 */
export function createScanCleanupMatchedSizeSignature(options: IScanCleanupOptions) {
    attachScanCleanupPageOverrideDefaults(options.pageOverrides, options.pageOverrideDefaults, options.marginsMm);
    const defaults = getScanCleanupPageOverrideDefaults(options.pageOverrides);
    const defaultSignature = JSON.stringify(matchedSizeOverrideSignature(defaults));
    const pageOverrides = Object.keys(options.pageOverrides)
        .map((pageKey) => {
            const signature = JSON.stringify(
                matchedSizeOverrideSignature(getScanCleanupPageOverride(options.pageOverrides, requirePageNumber(Number(pageKey)))),
            );
            return signature === defaultSignature ? null : [pageKey, signature];
        })
        .filter((entry): entry is [string, string] => entry !== null)
        .sort(([left], [right]) => Number(left) - Number(right));
    return scanCleanupSignatureToken(
        JSON.stringify({
            detection: createScanCleanupDetectionSignature(options),
            matchPageSize: options.matchPageSize,
            outputMode: options.outputMode,
            skipBlankPages: options.skipBlankPages,
            defaults: matchedSizeOverrideSignature(defaults),
            pageOverrides,
        }),
    );
}
