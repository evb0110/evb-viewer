import { requirePageNumber } from '@contracts/pageNumbers';
import type {
    IScanCleanupOptions,
    IScanCleanupPlacementAnchor,
    IScanCleanupPlacementAnchorX,
    TScanCleanupOutputHalf,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {
    IScanCleanupDetectionResult,
    IScanCleanupPlacementAnchorCalibration,
    IScanCleanupPlacementAnchorSummary,
    IScanCleanupPlacementAnchorSummaryIdentity,
} from '@contracts/scan-cleanup/ipc';
import { SCAN_CLEANUP_OUTPUT_HALVES } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    addScanCleanupInkReferenceSheet,
    collectScanCleanupSheetInkTops,
    createScanCleanupInkReference,
    resolveScanCleanupInkScale,
    resolveScanCleanupPlacementAnchorResolution,
    resolveScanCleanupSheetAnchors,
    usesScanCleanupInkAlignment,
    type IScanCleanupInkSheet,
    type IScanCleanupPlacementAnchorSample,
    type IScanCleanupSnappedInkTop,
    type TScanCleanupPlacementAnchorsByPage,
} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import {
    addScanCleanupPrintFrameSheet,
    countScanCleanupPrintFrameSheet,
    createScanCleanupPrintFrameCensus,
    createScanCleanupPrintFrameSampler,
    resolveScanCleanupPrintFrames,
    resolveScanCleanupSheetPrintAnchors,
} from '@evb/scan-cleanup/core/printFrames';
import { SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS } from '@contracts/scan-cleanup/inputLimits';
import type { IScanCleanupDetectionResultStore } from '@evb/scan-cleanup/core/types';

/** Calibration never retains more than this many samples or clusters. */
export const SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_SAMPLE_LIMIT = SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS;

export function toScanCleanupInkSheet(result: IScanCleanupDetectionResult): IScanCleanupInkSheet {
    return {
        pageNumber: result.pageNumber,
        layoutClassification: result.classification,
        evidence: result.pagePlanEvidence,
        metadata: result.sourcePageMetadata,
    };
}

function resolveSummaryInkTop(
    summary: Pick<IScanCleanupPlacementAnchorSummary, 'clusters' | 'toleranceNormalized'>,
    yNormalized: number,
): IScanCleanupSnappedInkTop {
    // A calibrated sample lies inside its own cluster. A page outside the
    // calibration window joins the nearest cluster that would still span at
    // most the tolerance with it, and otherwise keeps its own position.
    let cluster = summary.clusters.find((candidate) => yNormalized >= candidate.startNormalized && yNormalized <= candidate.endNormalized);
    let nearestDistance = Number.POSITIVE_INFINITY;
    for (const candidate of cluster === undefined ? summary.clusters : []) {
        const span = Math.max(candidate.endNormalized, yNormalized) - Math.min(candidate.startNormalized, yNormalized);
        const distance = Math.max(candidate.startNormalized - yNormalized, yNormalized - candidate.endNormalized);
        if (span <= summary.toleranceNormalized && distance < nearestDistance) {
            cluster = candidate;
            nearestDistance = distance;
        }
    }
    return {
        yNormalized,
        snappedNormalized: cluster?.valueNormalized ?? yNormalized,
        support: cluster?.size ?? 1,
    };
}

/**
 * Anchors for the `ink` outputs of one source sheet, keyed by output half and
 * given as measured ink tops on the reference height. The sheet's outputs are
 * resolved together because a spread moves as one sheet.
 */
export function resolveScanCleanupSheetAnchorsFromSummary(
    summary: Pick<IScanCleanupPlacementAnchorSummary, 'clusters' | 'topEdgeNormalized' | 'toleranceNormalized'>,
    inkTops: Partial<Record<TScanCleanupOutputHalf, number>>,
) {
    const snapped: Partial<Record<TScanCleanupOutputHalf, IScanCleanupSnappedInkTop>> = {};
    for (const half of SCAN_CLEANUP_OUTPUT_HALVES) {
        const yNormalized = inkTops[half];
        if (yNormalized !== undefined) {
            snapped[half] = resolveSummaryInkTop(summary, yNormalized);
        }
    }
    return resolveScanCleanupSheetAnchors(snapped, summary.topEdgeNormalized);
}

/**
 * One sheet's vertical and horizontal anchors, per output half: the shared
 * Y correction beside the print frame X, each axis present only where its
 * calibration places the output.
 */
function mergeScanCleanupPlacementAnchors(
    vertical: Partial<Record<TScanCleanupOutputHalf, IScanCleanupPlacementAnchor>>,
    horizontal: Partial<Record<TScanCleanupOutputHalf, IScanCleanupPlacementAnchorX>>,
) {
    const anchors: Partial<Record<TScanCleanupOutputHalf, IScanCleanupPlacementAnchor>> = {};
    for (const half of SCAN_CLEANUP_OUTPUT_HALVES) {
        const yNormalized = vertical[half]?.yNormalized;
        const x = horizontal[half];
        if (yNormalized !== undefined || x !== undefined) {
            anchors[half] = {
                ...(yNormalized === undefined ? {} : { yNormalized }),
                ...(x === undefined ? {} : { x }),
            };
        }
    }
    return anchors;
}

/**
 * The anchors of one sheet from a document's bounded calibration. Stored
 * results, bounded preview requests and conversion batches all resolve a
 * sheet through this, so they place it alike.
 */
export function resolveScanCleanupSheetPlacementAnchors(
    summary: Omit<IScanCleanupPlacementAnchorSummary, 'identity'>,
    options: IScanCleanupOptions,
    sheet: IScanCleanupInkSheet,
) {
    return mergeScanCleanupPlacementAnchors(
        resolveScanCleanupSheetAnchorsFromSummary(summary, collectScanCleanupSheetInkTops(options, sheet, summary.referenceHeightPoints)),
        summary.printFrames === undefined ? {} : resolveScanCleanupSheetPrintAnchors(summary.printFrames, options, sheet),
    );
}

export function resolveScanCleanupPlacementAnchorsFromResult(
    summary: IScanCleanupPlacementAnchorSummary,
    options: IScanCleanupOptions,
    result: IScanCleanupDetectionResult,
): IScanCleanupPlacementAnchorCalibration['placementAnchors'] {
    return resolveScanCleanupSheetPlacementAnchors(summary, options, toScanCleanupInkSheet(result));
}

/** Resolve every sheet through the same bounded calibration used by the store. */
export function resolveScanCleanupDocumentPlacementAnchors(
    options: IScanCleanupOptions,
    sheets: Iterable<IScanCleanupInkSheet>,
    summary?: IScanCleanupPlacementAnchorSummary,
): TScanCleanupPlacementAnchorsByPage {
    const anchorsByPage: TScanCleanupPlacementAnchorsByPage = new Map();
    if (!usesScanCleanupInkAlignment(options)) {
        return anchorsByPage;
    }
    const ordered = [...sheets].sort((left, right) => left.pageNumber - right.pageNumber);
    let calibration: Omit<IScanCleanupPlacementAnchorSummary, 'identity'> | undefined = summary;
    if (calibration === undefined) {
        const passes = calibrateScanCleanupPlacementAnchors(options);
        let pass = passes.next();
        while (!pass.done) {
            ordered.forEach(pass.value);
            pass = passes.next();
        }
        calibration = pass.value;
    }
    for (const sheet of ordered) {
        const anchors = resolveScanCleanupSheetPlacementAnchors(calibration, options, sheet);
        if (Object.keys(anchors).length > 0) {
            anchorsByPage.set(sheet.pageNumber, anchors);
        }
    }
    return anchorsByPage;
}

/** Read both calibration passes without materializing the detection store. */
export async function buildScanCleanupPlacementAnchorSummary({
    options,
    resultStore,
    signal,
    identity,
}: {
    options: IScanCleanupOptions;
    resultStore: Pick<IScanCleanupDetectionResultStore, 'forEachChunk'>;
    signal: AbortSignal;
    identity: IScanCleanupPlacementAnchorSummaryIdentity;
}): Promise<IScanCleanupPlacementAnchorSummary> {
    const passes = calibrateScanCleanupPlacementAnchors(options);
    let pass = passes.next();
    while (!pass.done) {
        const collect = pass.value;
        await resultStore.forEachChunk((results) => {
            signal.throwIfAborted();
            for (const result of results) {
                collect(toScanCleanupInkSheet(result));
            }
        });
        pass = passes.next();
    }
    return { ...pass.value, identity };
}

/**
 * The first pass counts the source-ordered evidence and finds its paper scale.
 * The second retains evenly spaced Y samples and frame landmarks.
 */
function* calibrateScanCleanupPlacementAnchors(
    options: IScanCleanupOptions,
): Generator<(sheet: IScanCleanupInkSheet) => void, Omit<IScanCleanupPlacementAnchorSummary, 'identity'>, void> {
    const reference = createScanCleanupInkReference();
    const census = createScanCleanupPrintFrameCensus();
    let sampleCount = 0;
    yield (sheet) => {
        addScanCleanupInkReferenceSheet(reference, options, sheet);
        countScanCleanupPrintFrameSheet(census, options, sheet);
        sampleCount += Object.keys(collectScanCleanupSheetInkTops(options, sheet, 0)).length;
    };

    const { referenceHeightPoints, toleranceNormalized } = resolveScanCleanupInkScale(reference);
    const candidateCount = Math.min(SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_SAMPLE_LIMIT, sampleCount);
    const targetOrdinalSet = new Set(
        candidateCount <= 1
            ? candidateCount === 0
                ? []
                : [0]
            : Array.from({ length: candidateCount }, (_, index) => Math.floor((index * (sampleCount - 1)) / (candidateCount - 1))),
    );
    const candidates: IScanCleanupPlacementAnchorSample[] = [];
    const printFrameSampler = createScanCleanupPrintFrameSampler(census);
    let ordinal = 0;
    yield (sheet) => {
        addScanCleanupPrintFrameSheet(printFrameSampler, options, sheet);
        const inkTops = collectScanCleanupSheetInkTops(options, sheet, referenceHeightPoints);
        for (const half of SCAN_CLEANUP_OUTPUT_HALVES) {
            const yNormalized = inkTops[half];
            if (yNormalized === undefined) {
                continue;
            }
            if (targetOrdinalSet.has(ordinal)) {
                candidates.push({ pageNumber: requirePageNumber(sheet.pageNumber), half, yNormalized });
            }
            ordinal += 1;
        }
    };
    if (ordinal !== sampleCount) {
        throw new Error(`Scan cleanup placement summary observed ${String(ordinal)} samples after counting ${String(sampleCount)}`);
    }

    const resolution = resolveScanCleanupPlacementAnchorResolution(candidates, toleranceNormalized);
    return {
        schemaVersion: 2,
        sampleCount,
        referenceHeightPoints,
        toleranceNormalized,
        topEdgeNormalized: resolution.topEdgeNormalized,
        clusters: resolution.clusters,
        printFrames: resolveScanCleanupPrintFrames(printFrameSampler),
    };
}
