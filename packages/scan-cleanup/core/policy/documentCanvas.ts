import {
    addScanCleanupPaperCohortRect,
    createScanCleanupPaperCohortTally,
    type IScanCleanupPaperCohortTally,
    isLargerScanCleanupPaperRect,
    mergeScanCleanupPaperCohortTallies,
    resolveScanCleanupDominantPaperCohort,
    resolveScanCleanupDominantPaperRect,
    resolveScanCleanupPaperCohortKey,
} from '@evb/scan-cleanup/core/policy/scanCleanupPaperCohort';
import {
    type IScanCleanupMatchedSizeReview,
    type IScanCleanupMatchedSizeReviewEntry,
    type IScanCleanupMatchedSizeReviewIdentity,
    SCAN_CLEANUP_MATCHED_SIZE_MATERIAL_RATIO,
    SCAN_CLEANUP_MATCHED_SIZE_REVIEW_MAX_ENTRIES,
} from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';
import type {
    IScanCleanupDocumentCanvasPlan,
    IScanCleanupOptions,
    IScanCleanupPagePlanEvidence,
    IScanCleanupSerializedCanvasAccumulator,
    IScanCleanupSerializedCanvasSummaryBucket,
    IScanCleanupSerializedPaperCohortTally,
    TScanCleanupLayoutByPage,
    TScanCleanupLayoutClassification,
    TScanCleanupWarningEvent,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { getScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    resolveScanCleanupMarginsMm,
    resolveScanCleanupPageLayout,
    resolveScanCleanupProducedHalves,
} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import { requirePageNumber, type TPageNumber } from '@contracts/pageNumbers';
import { detectPageRasterFromPageSize, type IScanCleanupPageRasterSource, type IPdfPageSize } from '@evb/scan-cleanup/core/types';
import type { IPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import { resolveScanCleanupMatchedCanvasMaxPixels, SCAN_CLEANUP_MAX_DIMENSION_PX } from '@evb/scan-cleanup/core/policy/effectiveOptions';
import { resolveScanCleanupPhysicalPageSize, SCAN_CLEANUP_PREVIEW_MAX_PIXELS } from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import { scanCleanupDetectionReportsContentBoxes } from '@evb/scan-cleanup/core/policy/scanCleanupDetectionResultPolicy';

/**
 * Resolves the intrinsic raster's scale and origin in the logical matched
 * canvas. Native reports placement offsets for that logical canvas, while a
 * materialized raster may begin after an intrinsic overflow tail has been
 * clipped. Every affine consumer must apply the same effective origin.
 */
export function resolveScanCleanupMatchedCanvasPlacement(input: {
    outputWidthPx: number;
    outputHeightPx: number;
    intrinsicRasterWidthPx?: number | null;
    intrinsicRasterHeightPx?: number | null;
    matchedCanvasContentWidthPx?: number | null;
    matchedCanvasContentHeightPx?: number | null;
    matchedCanvasIntrinsicOverflowLeftPx?: number | null;
    matchedCanvasIntrinsicOverflowTopPx?: number | null;
    placementOffsetXPx: number;
    placementOffsetYPx: number;
}) {
    const positiveFiniteOr = (value: number | null | undefined, fallback: number) =>
        typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : fallback;
    const contentWidthPx = positiveFiniteOr(input.matchedCanvasContentWidthPx, input.outputWidthPx);
    const contentHeightPx = positiveFiniteOr(input.matchedCanvasContentHeightPx, input.outputHeightPx);
    const intrinsicRasterWidthPx = positiveFiniteOr(input.intrinsicRasterWidthPx, input.outputWidthPx);
    const intrinsicRasterHeightPx = positiveFiniteOr(input.intrinsicRasterHeightPx, input.outputHeightPx);
    return {
        contentWidthPx,
        contentHeightPx,
        intrinsicRasterWidthPx,
        intrinsicRasterHeightPx,
        matchScaleX: contentWidthPx / intrinsicRasterWidthPx,
        matchScaleY: contentHeightPx / intrinsicRasterHeightPx,
        effectivePlacementOffsetXPx: input.placementOffsetXPx - (input.matchedCanvasIntrinsicOverflowLeftPx ?? 0),
        effectivePlacementOffsetYPx: input.placementOffsetYPx - (input.matchedCanvasIntrinsicOverflowTopPx ?? 0),
    };
}

export interface IScanCleanupOrientedRect {
    widthPoints: number;
    heightPoints: number;
}

/**
 * Stable bridge/cache identity for the document canvas the shared planner
 * already owns. Keep this beside the planner so callers never invent a second
 * representation of matched-page geometry.
 */
export function scanCleanupDocumentCanvasSignature(canvas: IScanCleanupDocumentCanvasPlan | null) {
    return JSON.stringify(canvas === null ? null : [canvas.widthPoints, canvas.heightPoints, canvas.widthPx, canvas.heightPx]);
}

/**
 * The rectangle a page is presented on: its physical page view turned by the
 * display rotation and scaled by `/UserUnit`. A landscape scan stored as a
 * rotated portrait page is a landscape rectangle here, which is what both the
 * preview raster and the assembled output actually show.
 */
function resolveScanCleanupOrientedPageRect(pageSize: IPdfPageSize): IScanCleanupOrientedRect {
    const physical = resolveScanCleanupPhysicalPageSize(pageSize);
    return {
        widthPoints: physical.widthPoints,
        heightPoints: physical.heightPoints,
    };
}

/**
 * How many output pages the sheet's presented width is divided into. A spread
 * carries two book pages side by side, so each produced page is half the sheet;
 * keeping one side of a spread produces one output that is still half a sheet.
 *
 * The answer comes from the layout the run will use — the page's own override,
 * then the document's layout mode — and, for pages left on automatic, from the
 * classification the caller has already observed for that page. A page nobody
 * has classified yet keeps its whole sheet: guessing that it is a spread
 * because its neighbours are would halve the rectangle the document is
 * normalized onto, which silently places every page that is *not* a spread at
 * half the document's scale. Measuring the sheet is the answer that can only
 * leave a page padded, never shrunk, and the run reports how many pages it had
 * to measure that way — see resolveScanCleanupUnclassifiedPages.
 */
function resolveSheetShares(options: IScanCleanupOptions, pageNumber: number, layoutByPage: TScanCleanupLayoutByPage | undefined) {
    const pageOverride = getScanCleanupPageOverride(
        options.pageOverrides,
        requirePageNumber(pageNumber),
        options.pageOverrideDefaults,
        options.marginsMm,
    );
    const layout = resolveScanCleanupPageLayout(options.layoutMode, pageOverride.layoutOverride);
    if (layout === 'force-two-page' || layout === 'keep-left' || layout === 'keep-right') {
        return 2;
    }
    if (layout === 'force-single') {
        return 1;
    }
    if (pageOverride.manualSplit !== null) {
        return 2;
    }
    return readObservedLayout(layoutByPage, pageNumber) === 'two-page-spread' ? 2 : 1;
}

/**
 * How many output pages a sheet produces: both halves of a split spread, one
 * kept half of it, or the whole sheet.
 */
function resolveProducedOutputCount(options: IScanCleanupOptions, pageNumber: number, shares: number) {
    const pageOverride = getScanCleanupPageOverride(
        options.pageOverrides,
        requirePageNumber(pageNumber),
        options.pageOverrideDefaults,
        options.marginsMm,
    );
    const layout = resolveScanCleanupPageLayout(options.layoutMode, pageOverride.layoutOverride);
    return layout === 'keep-left' || layout === 'keep-right' ? 1 : shares;
}

function isAutomaticLayout(options: IScanCleanupOptions, pageNumber: number) {
    const pageOverride = getScanCleanupPageOverride(
        options.pageOverrides,
        requirePageNumber(pageNumber),
        options.pageOverrideDefaults,
        options.marginsMm,
    );
    return pageOverride.manualSplit === null && resolveScanCleanupPageLayout(options.layoutMode, pageOverride.layoutOverride) === 'auto';
}

function readObservedLayout(layoutByPage: TScanCleanupLayoutByPage | undefined, pageNumber: number) {
    return layoutByPage?.[String(pageNumber)];
}

type TScanCleanupCanvasShare = 1 | 2;

const POINTS_PER_MM = 72 / 25.4;
const PLACEHOLDER_DPI = 72;
const PLAUSIBLE_PAGE_LONG_SIDE_MM = 500;
const PLACEHOLDER_SCAN_DPI = [300, 600] as const;

function resolvePlaceholderPlacementScale(pageSize: IPdfPageSize, orientedSheet: IScanCleanupOrientedRect) {
    const sourceDpi =
        ('sourceDpi' in pageSize && typeof pageSize.sourceDpi === 'number' ? pageSize.sourceDpi : undefined) ??
        detectPageRasterFromPageSize(pageSize)?.dpi;
    if (sourceDpi === undefined || !Number.isFinite(sourceDpi) || Math.abs(sourceDpi - PLACEHOLDER_DPI) > 0.5) {
        return 1;
    }
    const pageLongSideMm = Math.max(orientedSheet.widthPoints, orientedSheet.heightPoints) / POINTS_PER_MM;
    if (pageLongSideMm <= PLAUSIBLE_PAGE_LONG_SIDE_MM) {
        return 1;
    }
    const scanLongSidePx = (pageLongSideMm / 25.4) * sourceDpi;
    const scanDpi =
        PLACEHOLDER_SCAN_DPI.find((dpi) => (scanLongSidePx / dpi) * 25.4 <= PLAUSIBLE_PAGE_LONG_SIDE_MM) ?? PLACEHOLDER_SCAN_DPI[1];
    return scanDpi / sourceDpi;
}

/**
 * Records a sheet's cropped outputs and, when `vote` is set, its votes for the
 * produced paper they are matched on: once per page, where its whole-paper
 * vote is cast as well.
 */
function recordScanCleanupCroppedOutputs(
    bucket: IScanCleanupCanvasSummaryBucket,
    pageSize: IPdfPageSize,
    options: IScanCleanupOptions,
    shares: number,
    vote: boolean,
    observedLayout?: TScanCleanupLayoutClassification,
    pagePlanEvidence?: IScanCleanupPagePlanEvidence,
) {
    if (!options.crop) {
        return;
    }
    const pageOverride = getScanCleanupPageOverride(
        options.pageOverrides,
        requirePageNumber(pageSize.pageNumber),
        options.pageOverrideDefaults,
        options.marginsMm,
    );
    const orientedSheet = resolveScanCleanupOrientedPageRect({
        ...pageSize,
        rotation: pageSize.rotation + pageOverride.rotationDegrees,
    });
    const marginsMm = resolveScanCleanupMarginsMm(options.marginsMm, pageOverride);
    const placementScale = resolvePlaceholderPlacementScale(pageSize, orientedSheet);
    const marginWidthPoints = (marginsMm.leftMm + marginsMm.rightMm) * POINTS_PER_MM * placementScale;
    const marginHeightPoints = (marginsMm.topMm + marginsMm.bottomMm) * POINTS_PER_MM * placementScale;
    const evidenceCompatible =
        pagePlanEvidence !== undefined &&
        pagePlanEvidence.pageNumber === pageSize.pageNumber &&
        pagePlanEvidence.rotationDegrees === pageOverride.rotationDegrees;
    // The paper a crop is measured on is the turned sheet, so the crop and its
    // cohort vote share one orientation: a quarter-turned page votes beside
    // the pages its crop actually looks like.
    const paper = resolveScanCleanupOutputPageRect({ ...pageSize, rotation: pageSize.rotation + pageOverride.rotationDegrees }, shares);
    const halves = resolveScanCleanupProducedHalves(options, pageOverride, {
        layoutClassification: observedLayout ?? (evidenceCompatible ? pagePlanEvidence.layoutClassification : undefined),
        evidence: evidenceCompatible ? pagePlanEvidence : undefined,
    });
    const boxFor = (half: TScanCleanupCanvasHalf) => {
        const manualBox = pageOverride.manualContentBoxes?.[half];
        const detectedBox = evidenceCompatible ? pagePlanEvidence.outputs[half]?.contentBox : undefined;
        return manualBox !== undefined && manualBox.rotationDegrees === pageOverride.rotationDegrees ? manualBox : detectedBox;
    };
    // Skip blank pages drops a leaf this page's analyzed plan found no content
    // on, so it casts no vote for the matched paper. A hand-drawn box measures
    // no other leaf, and detection that withholds its boxes under Auto Dewarp
    // measured none, so neither makes a leaf known blank.
    const measured = options.skipBlankPages && evidenceCompatible && scanCleanupDetectionReportsContentBoxes(options);
    const skippedBlank = measured ? halves.filter((half) => boxFor(half) === undefined).length : 0;
    const voteWeight = Math.max(0, resolveProducedOutputCount(options, pageSize.pageNumber, shares) - skippedBlank);
    // A sheet with every leaf dropped has no paper to vote for.
    if (vote && voteWeight > 0) {
        addScanCleanupPaperCohortRect(bucket.croppedPaperCohorts, paper, voteWeight);
    }
    for (const half of halves) {
        const box = boxFor(half);
        if (
            box === undefined ||
            !Number.isFinite(box.widthNormalized) ||
            !Number.isFinite(box.heightNormalized) ||
            box.widthNormalized <= 0 ||
            box.heightNormalized <= 0
        ) {
            continue;
        }
        const widthPoints = box.widthNormalized * orientedSheet.widthPoints + marginWidthPoints;
        const heightPoints = box.heightNormalized * orientedSheet.heightPoints + marginHeightPoints;
        if (!Number.isFinite(widthPoints) || !Number.isFinite(heightPoints) || widthPoints <= 0 || heightPoints <= 0) {
            continue;
        }
        addScanCleanupCroppedOutput(bucket.croppedCohorts, resolveScanCleanupPaperCohortKey(paper), {
            pageNumber: pageSize.pageNumber,
            half,
            widthPoints,
            heightPoints,
        });
    }
}

type TScanCleanupCanvasHalf = 'full' | 'left' | 'right';

interface IScanCleanupCroppedOutput {
    pageNumber: number;
    half: TScanCleanupCanvasHalf;
    widthPoints: number;
    heightPoints: number;
}

/** A 1% logarithmic histogram of one axis: per grid cell, its count and largest value. */
type TScanCleanupExtentHistogram = Map<number, { count: number; max: number }>;

/**
 * The cropped outputs of one produced-paper cohort: their largest extents, a
 * bounded histogram of each axis, and the widest and tallest outputs by page,
 * the only ones a matched-size review can name.
 */
interface IScanCleanupCroppedCohort {
    count: number;
    widthPoints: number;
    heightPoints: number;
    widths: TScanCleanupExtentHistogram;
    heights: TScanCleanupExtentHistogram;
    widest: IScanCleanupCroppedOutput[];
    tallest: IScanCleanupCroppedOutput[];
}

type TScanCleanupCroppedCohorts = Map<string, IScanCleanupCroppedCohort>;

const EXTENT_GRID_STEP = Math.log(1.01);
/** Paper cohorts beyond this share one overflow cohort that is never dominant. */
const MAX_CROPPED_COHORTS = 64;
const OVERFLOW_CROPPED_COHORT = '*';
/**
 * Named outputs kept per cohort and axis. Counts stay exact while no cohort
 * holds more material outputs than this on one axis; the histogram still sizes
 * the canvas exactly either way.
 */
const RETAINED_CROPPED_OUTPUTS = 128;
const MATCHED_SIZE_REFERENCE_QUANTILE = 0.9;
const HALF_ORDER: Readonly<Record<TScanCleanupCanvasHalf, number>> = { full: 0, left: 1, right: 2 };

function compareCroppedOutputs(axis: 'widthPoints' | 'heightPoints') {
    return (left: IScanCleanupCroppedOutput, right: IScanCleanupCroppedOutput) =>
        right[axis] - left[axis] || left.pageNumber - right.pageNumber || HALF_ORDER[left.half] - HALF_ORDER[right.half];
}

function retainCroppedOutput(list: IScanCleanupCroppedOutput[], output: IScanCleanupCroppedOutput, axis: 'widthPoints' | 'heightPoints') {
    const compare = compareCroppedOutputs(axis);
    if (list.length >= RETAINED_CROPPED_OUTPUTS && compare(output, list[list.length - 1]!) >= 0) {
        return;
    }
    let index = list.findIndex((existing) => compare(output, existing) < 0);
    if (index < 0) {
        index = list.length;
    }
    list.splice(index, 0, output);
    if (list.length > RETAINED_CROPPED_OUTPUTS) {
        list.pop();
    }
}

function addToExtentHistogram(histogram: TScanCleanupExtentHistogram, value: number, count = 1, max = value) {
    const cell = Math.round(Math.log(value) / EXTENT_GRID_STEP);
    const existing = histogram.get(cell);
    if (existing === undefined) {
        histogram.set(cell, { count, max });
    } else {
        existing.count += count;
        existing.max = Math.max(existing.max, max);
    }
}

function createCroppedCohort(): IScanCleanupCroppedCohort {
    return {
        count: 0,
        widthPoints: 0,
        heightPoints: 0,
        widths: new Map(),
        heights: new Map(),
        widest: [],
        tallest: [],
    };
}

function resolveCroppedCohort(cohorts: TScanCleanupCroppedCohorts, key: string) {
    const existing = cohorts.get(key);
    if (existing !== undefined) {
        return existing;
    }
    const cohortKey = cohorts.size >= MAX_CROPPED_COHORTS ? OVERFLOW_CROPPED_COHORT : key;
    const cohort = cohorts.get(cohortKey) ?? createCroppedCohort();
    cohorts.set(cohortKey, cohort);
    return cohort;
}

function addScanCleanupCroppedOutput(cohorts: TScanCleanupCroppedCohorts, key: string, output: IScanCleanupCroppedOutput) {
    const cohort = resolveCroppedCohort(cohorts, key);
    cohort.count += 1;
    cohort.widthPoints = Math.max(cohort.widthPoints, output.widthPoints);
    cohort.heightPoints = Math.max(cohort.heightPoints, output.heightPoints);
    addToExtentHistogram(cohort.widths, output.widthPoints);
    addToExtentHistogram(cohort.heights, output.heightPoints);
    retainCroppedOutput(cohort.widest, output, 'widthPoints');
    retainCroppedOutput(cohort.tallest, output, 'heightPoints');
}

function mergeCroppedCohorts(sources: readonly TScanCleanupCroppedCohorts[]): TScanCleanupCroppedCohorts {
    const merged: TScanCleanupCroppedCohorts = new Map();
    for (const source of sources) {
        for (const [key, cohort] of source) {
            const target = resolveCroppedCohort(merged, key);
            target.count += cohort.count;
            target.widthPoints = Math.max(target.widthPoints, cohort.widthPoints);
            target.heightPoints = Math.max(target.heightPoints, cohort.heightPoints);
            for (const [cell, bin] of cohort.widths) {
                addToExtentHistogram(target.widths, Math.exp(cell * EXTENT_GRID_STEP), bin.count, bin.max);
            }
            for (const [cell, bin] of cohort.heights) {
                addToExtentHistogram(target.heights, Math.exp(cell * EXTENT_GRID_STEP), bin.count, bin.max);
            }
            for (const output of cohort.widest) {
                retainCroppedOutput(target.widest, output, 'widthPoints');
            }
            for (const output of cohort.tallest) {
                retainCroppedOutput(target.tallest, output, 'heightPoints');
            }
        }
    }
    return merged;
}

/** The largest value at or below which `quantile` of the histogram lies. */
function extentQuantile(histograms: readonly TScanCleanupExtentHistogram[], quantile: number) {
    const bins = new Map<number, { count: number; max: number }>();
    let total = 0;
    for (const histogram of histograms) {
        for (const [cell, bin] of histogram) {
            const existing = bins.get(cell);
            bins.set(
                cell,
                existing === undefined ? { ...bin } : { count: existing.count + bin.count, max: Math.max(existing.max, bin.max) },
            );
            total += bin.count;
        }
    }
    let seen = 0;
    for (const cell of [...bins.keys()].sort((left, right) => left - right)) {
        const bin = bins.get(cell)!;
        seen += bin.count;
        if (seen >= total * quantile) {
            return bin.max;
        }
    }
    return 0;
}

function retainedCroppedOutputs(cohort: IScanCleanupCroppedCohort) {
    const outputs = new Map<string, IScanCleanupCroppedOutput>();
    for (const output of [...cohort.widest, ...cohort.tallest]) {
        outputs.set(`${String(output.pageNumber)}:${output.half}`, output);
    }
    return [...outputs.values()];
}

function materialAxes(output: IScanCleanupOrientedRect, reference: IScanCleanupOrientedRect) {
    const width = output.widthPoints >= reference.widthPoints * SCAN_CLEANUP_MATCHED_SIZE_MATERIAL_RATIO;
    const height = output.heightPoints >= reference.heightPoints * SCAN_CLEANUP_MATCHED_SIZE_MATERIAL_RATIO;
    return width && height ? 'both' : width ? 'width' : height ? 'height' : null;
}

interface IScanCleanupCroppedMatchedSize {
    canvas: IScanCleanupOrientedRect;
    reference: IScanCleanupOrientedRect;
    entries: IScanCleanupMatchedSizeReviewEntry[];
}

function reviewEntry(
    output: IScanCleanupCroppedOutput,
    axes: NonNullable<ReturnType<typeof materialAxes>>,
    role: IScanCleanupMatchedSizeReviewEntry['role'],
): IScanCleanupMatchedSizeReviewEntry {
    return {
        pageNumber: requirePageNumber(output.pageNumber),
        half: output.half === 'full' ? 'whole' : output.half,
        axes,
        role,
        widthPoints: output.widthPoints,
        heightPoints: output.heightPoints,
    };
}

/**
 * The one cropped matched-size decision preview, conversion and review share.
 *
 * With a dominant produced-paper cohort, its own largest crops set the target,
 * so its leaves keep their native scale. An output outside that cohort grows
 * the target only while it stays within the material ratio of it; a larger one
 * is fitted down onto the canvas with all of its content instead of enlarging
 * every page. Without a dominant cohort every crop counts, as before.
 *
 * Review entries compare each output with the typical (p90) extent of the
 * cohort that sizes the canvas, so an ordinary widest leaf is no finding while
 * a crop that drags every page wider is.
 */
function resolveCroppedMatchedSize(
    buckets: readonly IScanCleanupCanvasSummaryBucket[],
    voteOnPaper: boolean,
): IScanCleanupCroppedMatchedSize | null {
    const cohorts = mergeCroppedCohorts(buckets.map((bucket) => bucket.croppedCohorts));
    if (cohorts.size === 0) {
        return null;
    }
    const dominantKeys = voteOnPaper
        ? resolveScanCleanupDominantPaperCohort(mergeScanCleanupPaperCohortTallies(buckets.map((bucket) => bucket.croppedPaperCohorts)))
              ?.keys
        : undefined;
    const dominant = [...cohorts].filter(([key]) => dominantKeys?.has(key) === true).map(([, cohort]) => cohort);
    const sizing = dominant.length > 0 ? dominant : [...cohorts.values()];
    const reference = {
        widthPoints: extentQuantile(
            sizing.map((cohort) => cohort.widths),
            MATCHED_SIZE_REFERENCE_QUANTILE,
        ),
        heightPoints: extentQuantile(
            sizing.map((cohort) => cohort.heights),
            MATCHED_SIZE_REFERENCE_QUANTILE,
        ),
    };
    const canvas = {
        widthPoints: Math.max(...sizing.map((cohort) => cohort.widthPoints)),
        heightPoints: Math.max(...sizing.map((cohort) => cohort.heightPoints)),
    };
    const fitted: IScanCleanupMatchedSizeReviewEntry[] = [];
    // Every crop the canvas was sized over, a minority one admitted beside
    // the dominant cohort included, is a candidate for what sets the size.
    const admitted = sizing.flatMap(retainedCroppedOutputs);
    if (dominant.length > 0) {
        const dominantTarget = { ...canvas };
        for (const [key, cohort] of cohorts) {
            if (dominantKeys?.has(key) === true) {
                continue;
            }
            if (materialAxes(cohort, dominantTarget) === null) {
                canvas.widthPoints = Math.max(canvas.widthPoints, cohort.widthPoints);
                canvas.heightPoints = Math.max(canvas.heightPoints, cohort.heightPoints);
                admitted.push(...retainedCroppedOutputs(cohort));
                continue;
            }
            for (const output of retainedCroppedOutputs(cohort)) {
                const axes = materialAxes(output, dominantTarget);
                if (axes === null) {
                    canvas.widthPoints = Math.max(canvas.widthPoints, output.widthPoints);
                    canvas.heightPoints = Math.max(canvas.heightPoints, output.heightPoints);
                    admitted.push(output);
                } else {
                    fitted.push(reviewEntry(output, axes, 'fitted-to-canvas'));
                }
            }
        }
    }
    // An output sets the size only on the material axes it reaches the
    // canvas on; another page may set the other one.
    const drivers = admitted.flatMap((output) => {
        const axes = materialAxes(output, reference);
        if (axes === null) {
            return [];
        }
        const width = axes !== 'height' && output.widthPoints >= canvas.widthPoints;
        const height = axes !== 'width' && output.heightPoints >= canvas.heightPoints;
        const setAxes = width && height ? 'both' : width ? 'width' : height ? 'height' : null;
        return [setAxes === null ? reviewEntry(output, axes, 'oversized-peer') : reviewEntry(output, setAxes, 'sets-size')];
    });
    return {
        canvas,
        reference,
        entries: [...drivers, ...fitted],
    };
}

export interface IScanCleanupCanvasSummaryBucket {
    count: number;
    hasContinuousTone: boolean;
    largestOutputRect: IScanCleanupOrientedRect | null;
    paperCohorts: IScanCleanupPaperCohortTally;
    /**
     * The produced-paper votes cropped matching weighs: each output on the
     * turned sheet its crop is measured on, without the blank leaves Skip
     * blank pages drops.
     */
    croppedPaperCohorts: IScanCleanupPaperCohortTally;
    /** Cropped outputs by the produced-paper cohort of the sheet they come from. */
    croppedCohorts: TScanCleanupCroppedCohorts;
}

/**
 * The bounded state needed to answer the document-canvas decision. The two
 * automatic layout buckets are the only dynamic groups, so this remains a
 * constant-size summary even when the source has millions of pages.
 */
export interface IScanCleanupDocumentCanvasAccumulator {
    producedPageCount: number;
    unclassifiedAutomaticPageCount: number;
    forced: IScanCleanupCanvasSummaryBucket;
    automaticSingle: IScanCleanupCanvasSummaryBucket;
    automaticSpread: IScanCleanupCanvasSummaryBucket;
    automaticUnclassified: IScanCleanupCanvasSummaryBucket;
    firstObservedAutomaticShare: TScanCleanupCanvasShare | null;
}

function createScanCleanupCanvasSummaryBucket(): IScanCleanupCanvasSummaryBucket {
    return {
        count: 0,
        hasContinuousTone: false,
        largestOutputRect: null,
        paperCohorts: createScanCleanupPaperCohortTally(),
        croppedPaperCohorts: createScanCleanupPaperCohortTally(),
        croppedCohorts: new Map(),
    };
}

export function createScanCleanupDocumentCanvasAccumulator(): IScanCleanupDocumentCanvasAccumulator {
    return {
        producedPageCount: 0,
        unclassifiedAutomaticPageCount: 0,
        forced: createScanCleanupCanvasSummaryBucket(),
        automaticSingle: createScanCleanupCanvasSummaryBucket(),
        automaticSpread: createScanCleanupCanvasSummaryBucket(),
        automaticUnclassified: createScanCleanupCanvasSummaryBucket(),
        firstObservedAutomaticShare: null,
    };
}

function serializePaperCohortTally(tally: IScanCleanupPaperCohortTally): IScanCleanupSerializedPaperCohortTally {
    return {
        total: tally.total,
        tallestHeightPoints: tally.tallestHeightPoints,
        cohorts: [...tally.cohorts.entries()].map(([key, cohort]) => [
            key,
            {
                count: cohort.count,
                rect: {
                    widthPoints: cohort.rect.widthPoints,
                    heightPoints: cohort.rect.heightPoints,
                },
            },
        ]),
    };
}

function deserializePaperCohortTally(serialized: IScanCleanupSerializedPaperCohortTally): IScanCleanupPaperCohortTally {
    return {
        total: serialized.total,
        tallestHeightPoints: serialized.tallestHeightPoints,
        cohorts: new Map(
            serialized.cohorts.map(([key, cohort]) => [
                key,
                {
                    count: cohort.count,
                    rect: {
                        widthPoints: cohort.rect.widthPoints,
                        heightPoints: cohort.rect.heightPoints,
                    },
                },
            ]),
        ),
    };
}

function serializeCanvasSummaryBucket(bucket: IScanCleanupCanvasSummaryBucket): IScanCleanupSerializedCanvasSummaryBucket {
    return {
        count: bucket.count,
        hasContinuousTone: bucket.hasContinuousTone,
        largestOutputRect: bucket.largestOutputRect === null ? null : { ...bucket.largestOutputRect },
        paperCohorts: serializePaperCohortTally(bucket.paperCohorts),
        croppedPaperCohorts: serializePaperCohortTally(bucket.croppedPaperCohorts),
        croppedCohorts: [...bucket.croppedCohorts.entries()].map(([key, cohort]) => [
            key,
            {
                count: cohort.count,
                widthPoints: cohort.widthPoints,
                heightPoints: cohort.heightPoints,
                widths: [...cohort.widths.entries()].map(([cell, bin]) => [cell, { count: bin.count, max: bin.max }]),
                heights: [...cohort.heights.entries()].map(([cell, bin]) => [cell, { count: bin.count, max: bin.max }]),
                widest: cohort.widest.map((output) => ({ ...output })),
                tallest: cohort.tallest.map((output) => ({ ...output })),
            },
        ]),
    };
}

function deserializeCanvasSummaryBucket(serialized: IScanCleanupSerializedCanvasSummaryBucket): IScanCleanupCanvasSummaryBucket {
    return {
        count: serialized.count,
        hasContinuousTone: serialized.hasContinuousTone,
        largestOutputRect: serialized.largestOutputRect === null ? null : { ...serialized.largestOutputRect },
        paperCohorts: deserializePaperCohortTally(serialized.paperCohorts),
        croppedPaperCohorts: deserializePaperCohortTally(serialized.croppedPaperCohorts),
        croppedCohorts: new Map(
            serialized.croppedCohorts.map(([key, cohort]) => [
                key,
                {
                    count: cohort.count,
                    widthPoints: cohort.widthPoints,
                    heightPoints: cohort.heightPoints,
                    widths: new Map(cohort.widths.map(([cell, bin]) => [cell, { count: bin.count, max: bin.max }])),
                    heights: new Map(cohort.heights.map(([cell, bin]) => [cell, { count: bin.count, max: bin.max }])),
                    widest: cohort.widest.map((output) => ({ ...output })),
                    tallest: cohort.tallest.map((output) => ({ ...output })),
                },
            ]),
        ),
    };
}

/** Converts a bounded canvas accumulator into plain structured-cloneable data for IPC. */
export function serializeScanCleanupDocumentCanvasAccumulator(
    accumulator: IScanCleanupDocumentCanvasAccumulator,
): IScanCleanupSerializedCanvasAccumulator {
    return {
        producedPageCount: accumulator.producedPageCount,
        unclassifiedAutomaticPageCount: accumulator.unclassifiedAutomaticPageCount,
        forced: serializeCanvasSummaryBucket(accumulator.forced),
        automaticSingle: serializeCanvasSummaryBucket(accumulator.automaticSingle),
        automaticSpread: serializeCanvasSummaryBucket(accumulator.automaticSpread),
        automaticUnclassified: serializeCanvasSummaryBucket(accumulator.automaticUnclassified),
        firstObservedAutomaticShare: accumulator.firstObservedAutomaticShare,
    };
}

/** Rehydrates a plain structured-cloneable canvas accumulator returned over IPC. */
export function deserializeScanCleanupDocumentCanvasAccumulator(
    serialized: IScanCleanupSerializedCanvasAccumulator,
): IScanCleanupDocumentCanvasAccumulator {
    return {
        producedPageCount: serialized.producedPageCount,
        unclassifiedAutomaticPageCount: serialized.unclassifiedAutomaticPageCount,
        forced: deserializeCanvasSummaryBucket(serialized.forced),
        automaticSingle: deserializeCanvasSummaryBucket(serialized.automaticSingle),
        automaticSpread: deserializeCanvasSummaryBucket(serialized.automaticSpread),
        automaticUnclassified: deserializeCanvasSummaryBucket(serialized.automaticUnclassified),
        firstObservedAutomaticShare: serialized.firstObservedAutomaticShare,
    };
}

function addScanCleanupCanvasSummaryPage(
    bucket: IScanCleanupCanvasSummaryBucket,
    pageSize: IPdfPageSize,
    options: IScanCleanupOptions,
    shares: number,
    observedLayout?: TScanCleanupLayoutClassification,
    pagePlanEvidence?: IScanCleanupPagePlanEvidence,
) {
    bucket.count += 1;
    const outputMode =
        getScanCleanupPageOverride(
            options.pageOverrides,
            requirePageNumber(pageSize.pageNumber),
            options.pageOverrideDefaults,
            options.marginsMm,
        ).outputModeOverride ?? options.outputMode;
    bucket.hasContinuousTone ||= outputMode !== 'bw';
    const outputRect = resolveScanCleanupOutputPageRect(pageSize, shares);
    addScanCleanupPaperCohortRect(bucket.paperCohorts, outputRect, resolveProducedOutputCount(options, pageSize.pageNumber, shares));
    if (isLargerScanCleanupPaperRect(outputRect, bucket.largestOutputRect)) {
        bucket.largestOutputRect = outputRect;
    }
    recordScanCleanupCroppedOutputs(bucket, pageSize, options, shares, true, observedLayout, pagePlanEvidence);
}

/** Add one page's geometry to the constant-size canvas summary. */
export function addScanCleanupDocumentCanvasPage(
    accumulator: IScanCleanupDocumentCanvasAccumulator,
    pageSize: IPdfPageSize,
    options: IScanCleanupOptions,
    observedLayout?: TScanCleanupLayoutClassification,
    pagePlanEvidence?: IScanCleanupPagePlanEvidence,
) {
    const pageOverride = getScanCleanupPageOverride(
        options.pageOverrides,
        requirePageNumber(pageSize.pageNumber),
        options.pageOverrideDefaults,
        options.marginsMm,
    );
    if (pageOverride.excluded) {
        return false;
    }
    accumulator.producedPageCount += 1;
    if (!isAutomaticLayout(options, pageSize.pageNumber)) {
        addScanCleanupCanvasSummaryPage(
            accumulator.forced,
            pageSize,
            options,
            resolveSheetShares(options, pageSize.pageNumber, { [String(pageSize.pageNumber)]: observedLayout }),
            observedLayout,
            pagePlanEvidence,
        );
        return false;
    }
    if (observedLayout === undefined) {
        accumulator.unclassifiedAutomaticPageCount += 1;
        addScanCleanupCanvasSummaryPage(accumulator.automaticUnclassified, pageSize, options, 1, undefined, pagePlanEvidence);
        return true;
    }
    addScanCleanupDocumentCanvasObservedPage(accumulator, pageSize, options, observedLayout, pagePlanEvidence);
    return false;
}

/**
 * Add a known automatic-layout observation to its bounded share bucket. The
 * caller supplies the page from its current geometry window, so no geometry
 * cache grows with the document.
 */
export function addScanCleanupDocumentCanvasObservedPage(
    accumulator: IScanCleanupDocumentCanvasAccumulator,
    pageSize: IPdfPageSize,
    options: IScanCleanupOptions,
    observedLayout: TScanCleanupLayoutClassification,
    pagePlanEvidence?: IScanCleanupPagePlanEvidence,
) {
    if (
        getScanCleanupPageOverride(
            options.pageOverrides,
            requirePageNumber(pageSize.pageNumber),
            options.pageOverrideDefaults,
            options.marginsMm,
        ).excluded
    ) {
        return;
    }
    if (!isAutomaticLayout(options, pageSize.pageNumber)) {
        recordScanCleanupCroppedOutputs(
            accumulator.forced,
            pageSize,
            options,
            resolveSheetShares(options, pageSize.pageNumber, { [String(pageSize.pageNumber)]: observedLayout }),
            false,
            observedLayout,
            pagePlanEvidence,
        );
        return;
    }
    const shares = resolveSheetShares(options, pageSize.pageNumber, { [String(pageSize.pageNumber)]: observedLayout });
    const bucket = shares === 2 ? accumulator.automaticSpread : accumulator.automaticSingle;
    accumulator.firstObservedAutomaticShare ??= shares === 2 ? 2 : 1;
    addScanCleanupCanvasSummaryPage(bucket, pageSize, options, shares, observedLayout, pagePlanEvidence);
}

/**
 * `voteOnPaper` is false only while unknown automatic pages are summarized as
 * whole sheets beside their observed layout bucket: a page can sit in both,
 * so a vote would count it twice. Those interim answers keep the largest.
 */
function resolveScanCleanupCanvasSummaryRect(
    buckets: readonly IScanCleanupCanvasSummaryBucket[],
    voteOnPaper: boolean,
    preferCroppedExtent: boolean,
    allowUncroppedFallback: boolean,
) {
    let largest: IScanCleanupOrientedRect | null = null;
    let hasContinuousTone = false;
    for (const bucket of buckets) {
        hasContinuousTone ||= bucket.hasContinuousTone;
        if (bucket.largestOutputRect !== null && isLargerScanCleanupPaperRect(bucket.largestOutputRect, largest)) {
            largest = bucket.largestOutputRect;
        }
    }
    if (preferCroppedExtent) {
        const cropped = resolveCroppedMatchedSize(buckets, voteOnPaper);
        if (cropped !== null) {
            return {
                canvas: cropped.canvas,
                cropped,
                hasContinuousTone,
            };
        }
        if (!allowUncroppedFallback) {
            return {
                canvas: null,
                hasContinuousTone,
            };
        }
    }
    const dominant = voteOnPaper
        ? resolveScanCleanupDominantPaperRect(mergeScanCleanupPaperCohortTallies(buckets.map((bucket) => bucket.paperCohorts)))
        : null;
    return {
        canvas: dominant ?? largest,
        hasContinuousTone,
    };
}

function resolveCanvasMaxPixels(configuredMaxPixels: number, rasterMaxPixels: number | undefined) {
    return rasterMaxPixels === undefined ? configuredMaxPixels : Math.max(1, Math.min(configuredMaxPixels, Math.floor(rasterMaxPixels)));
}

/**
 * The canvas decision for the buckets a caller's evidence allows: every
 * bucket once layouts are complete; otherwise forced pages plus either every
 * unknown sheet measured whole (`provisional` false, the fail-safe) or only
 * the dominant observed layout cohort (`provisional` true, preview).
 */
function resolveScanCleanupCanvasDecisionFromAccumulator(
    accumulator: IScanCleanupDocumentCanvasAccumulator,
    renderDpi: number,
    options: IScanCleanupOptions,
    layoutEvidenceComplete: boolean,
    provisional: boolean,
    rasterMaxPixels?: number,
) {
    if (accumulator.producedPageCount === 0 || !Number.isFinite(renderDpi) || renderDpi <= 0) {
        return null;
    }
    const dominantCandidates =
        accumulator.firstObservedAutomaticShare === 2
            ? [accumulator.automaticSpread, accumulator.automaticSingle]
            : [accumulator.automaticSingle, accumulator.automaticSpread];
    if (layoutEvidenceComplete) {
        return resolveScanCleanupCanvasDecisionFromBuckets(
            [accumulator.forced, accumulator.automaticSingle, accumulator.automaticSpread, accumulator.automaticUnclassified],
            renderDpi,
            true,
            options.crop,
            true,
            [],
            rasterMaxPixels,
        );
    }
    if (provisional) {
        return resolveScanCleanupCanvasDecisionFromBuckets(
            [accumulator.forced],
            renderDpi,
            true,
            options.crop,
            true,
            dominantCandidates,
            rasterMaxPixels,
        );
    }
    // Unknown automatic pages must still contribute their whole sheet.
    // A partial observation cannot safely halve the document canvas: an
    // unclassified page may be a single sheet even when the first verdict
    // was a spread. This is the same conservative answer as the legacy
    // page-array planner and keeps an all-unknown document measurable.
    return resolveScanCleanupCanvasDecisionFromBuckets(
        [accumulator.forced, accumulator.automaticUnclassified],
        renderDpi,
        false,
        options.crop,
        true,
        dominantCandidates,
        rasterMaxPixels,
    );
}

/** Resolve the canvas from bounded summary state rather than page arrays. */
export function resolveScanCleanupDocumentCanvasFromAccumulator(
    accumulator: IScanCleanupDocumentCanvasAccumulator,
    renderDpi: number,
    options: IScanCleanupOptions,
    layoutEvidenceComplete = false,
    rasterMaxPixels?: number,
): IScanCleanupDocumentCanvasPlan | null {
    return (
        resolveScanCleanupCanvasDecisionFromAccumulator(accumulator, renderDpi, options, layoutEvidenceComplete, false, rasterMaxPixels)
            ?.plan ?? null
    );
}

/**
 * Resolve the preview canvas from only the layout cohorts already observed.
 * Unknown automatic pages are deliberately omitted while reconciliation is
 * open, matching the page-array provisional planner without retaining those
 * pages in memory.
 */
export function resolveScanCleanupProvisionalDocumentCanvasFromAccumulator(
    accumulator: IScanCleanupDocumentCanvasAccumulator,
    renderDpi: number,
    options: IScanCleanupOptions,
    layoutEvidenceComplete = false,
    rasterMaxPixels?: number,
): IScanCleanupDocumentCanvasPlan | null {
    return (
        resolveScanCleanupCanvasDecisionFromAccumulator(accumulator, renderDpi, options, layoutEvidenceComplete, true, rasterMaxPixels)
            ?.plan ?? null
    );
}

export interface IScanCleanupPreviewCanvasPlan {
    /** The canvas the preview presents, or null when it matches no page size. */
    documentCanvas: IScanCleanupDocumentCanvasPlan | null;
    /** The canvas a lossless preview checks its pages against for resampling. */
    matchingCanvas: IScanCleanupDocumentCanvasPlan | null;
    /** The page's preview DPI, lowered onto the canvas grid. */
    basePreviewDpi: number;
    /** The processing DPI for a requested one, on the canvas grid at that DPI. */
    resolveProcessingDpi: (requestedDpi: number) => number;
}

/**
 * The matched-canvas plan of one preview page. Desktop and browser previews
 * both resolve it here from the same leaf accumulator the export plans from,
 * so neither host can present a canvas or grid the other would not.
 */
export function resolveScanCleanupPreviewCanvasPlan(input: {
    /** Null when the preview matches no page size or could not measure the document. */
    accumulator: IScanCleanupDocumentCanvasAccumulator | null;
    previewDpi: number;
    pagePreviewRenderDpi: number;
    options: IScanCleanupOptions;
    layoutEvidenceComplete: boolean;
    rasterMaxPixels?: number | undefined;
    /** A detail tile replays the canvas its base was rendered on. */
    frozenCanvas?: IScanCleanupDocumentCanvasPlan | null | undefined;
}): IScanCleanupPreviewCanvasPlan {
    const { accumulator, options, layoutEvidenceComplete } = input;
    const rasterMaxPixels =
        input.rasterMaxPixels === undefined
            ? SCAN_CLEANUP_PREVIEW_MAX_PIXELS
            : Math.max(1, Math.min(Math.floor(input.rasterMaxPixels), SCAN_CLEANUP_PREVIEW_MAX_PIXELS));
    const provisionalAt = (dpi: number) =>
        accumulator === null
            ? null
            : resolveScanCleanupProvisionalDocumentCanvasFromAccumulator(
                  accumulator,
                  dpi,
                  options,
                  layoutEvidenceComplete,
                  rasterMaxPixels,
              );
    const documentCanvas = input.frozenCanvas !== undefined ? input.frozenCanvas : provisionalAt(input.previewDpi);
    const matchingCanvas =
        options.preserveOriginalQuality === true && accumulator !== null
            ? (documentCanvas ??
              resolveScanCleanupDocumentCanvasFromAccumulator(
                  accumulator,
                  input.previewDpi,
                  options,
                  layoutEvidenceComplete,
                  rasterMaxPixels,
              ))
            : null;
    const basePreviewDpi =
        documentCanvas === null
            ? input.pagePreviewRenderDpi
            : Math.min(input.pagePreviewRenderDpi, resolveScanCleanupDocumentCanvasRenderDpi(input.pagePreviewRenderDpi, documentCanvas));
    return {
        documentCanvas,
        matchingCanvas,
        basePreviewDpi,
        resolveProcessingDpi: (requestedDpi) => {
            const processingCanvas = documentCanvas !== null && requestedDpi > basePreviewDpi ? provisionalAt(requestedDpi) : null;
            return resolveScanCleanupDocumentCanvasRenderDpi(requestedDpi, processingCanvas);
        },
    };
}

/**
 * Which outputs cause the matched page size, from the very decision that
 * sized the canvas for the same accumulator, options and evidence state, so a
 * review can never disagree with the preview or the output it explains. Null
 * when the run matches no page size. `provisional` selects the preview's
 * provisional canvas while layouts are open, as
 * {@link resolveScanCleanupProvisionalDocumentCanvasFromAccumulator} does.
 */
export function resolveScanCleanupMatchedSizeReviewFromAccumulator(input: {
    accumulator: IScanCleanupDocumentCanvasAccumulator;
    renderDpi: number;
    options: IScanCleanupOptions;
    layoutEvidenceComplete: boolean;
    provisional: boolean;
    identity: IScanCleanupMatchedSizeReviewIdentity;
    rasterMaxPixels?: number;
}): IScanCleanupMatchedSizeReview | null {
    if (!input.options.matchPageSize) {
        return null;
    }
    const decision = resolveScanCleanupCanvasDecisionFromAccumulator(
        input.accumulator,
        input.renderDpi,
        input.options,
        input.layoutEvidenceComplete,
        input.provisional,
        input.rasterMaxPixels,
    );
    if (decision === null) {
        return null;
    }
    const byPage = (left: IScanCleanupMatchedSizeReviewEntry, right: IScanCleanupMatchedSizeReviewEntry) =>
        left.pageNumber - right.pageNumber ||
        HALF_ORDER[left.half === 'whole' ? 'full' : left.half] - HALF_ORDER[right.half === 'whole' ? 'full' : right.half];
    const entries = decision.cropped?.entries ?? [];
    // The outputs that set the size are named before any peer or fitted
    // output, and the first to set each axis before the rest of them, so a
    // cap never drops the page either matched extent comes from.
    const setters = entries.filter((entry) => entry.role === 'sets-size').sort(byPage);
    const firstSetter = (axis: 'width' | 'height') => setters.find((entry) => entry.axes === axis || entry.axes === 'both');
    const reserved = new Set([firstSetter('width'), firstSetter('height')].filter((entry) => entry !== undefined));
    const named = [
        ...reserved,
        ...setters.filter((entry) => !reserved.has(entry)),
        ...entries.filter((entry) => entry.role !== 'sets-size').sort(byPage),
    ]
        .slice(0, SCAN_CLEANUP_MATCHED_SIZE_REVIEW_MAX_ENTRIES)
        .sort(byPage);
    const reference = decision.cropped?.reference;
    return {
        identity: input.identity,
        appliedPolicy: decision.cropped === undefined ? 'paper-matched' : 'cropped-matched',
        settled: input.layoutEvidenceComplete,
        targetWidthPoints: decision.plan.widthPoints,
        targetHeightPoints: decision.plan.heightPoints,
        ...(reference === undefined || !(reference.widthPoints > 0 && reference.heightPoints > 0)
            ? {}
            : { referenceWidthPoints: reference.widthPoints, referenceHeightPoints: reference.heightPoints }),
        entries: named,
        totalCount: new Set(entries.map((entry) => entry.pageNumber)).size,
    };
}

function resolveScanCleanupCanvasDecisionFromBuckets(
    buckets: readonly IScanCleanupCanvasSummaryBucket[],
    renderDpi: number,
    voteOnPaper: boolean,
    preferCroppedExtent: boolean,
    allowUncroppedFallback: boolean,
    dominantCandidates: readonly IScanCleanupCanvasSummaryBucket[] = [],
    rasterMaxPixels?: number,
): { plan: IScanCleanupDocumentCanvasPlan; cropped: IScanCleanupCroppedMatchedSize | undefined } | null {
    const dominant = dominantCandidates.reduce<IScanCleanupCanvasSummaryBucket | null>((best, candidate) => {
        if (candidate.count === 0) {
            return best;
        }
        if (best === null || candidate.count > best.count) {
            return candidate;
        }
        return best;
    }, null);
    const selectedBuckets = dominant === null ? buckets : [...buckets, dominant];
    const summary = resolveScanCleanupCanvasSummaryRect(selectedBuckets, voteOnPaper, preferCroppedExtent, allowUncroppedFallback);
    const { canvas, hasContinuousTone } = summary;
    if (canvas === null) {
        return null;
    }
    const maxPixels = resolveCanvasMaxPixels(
        resolveScanCleanupMatchedCanvasMaxPixels([hasContinuousTone ? 'color' : 'bw']),
        rasterMaxPixels,
    );
    const dpi = resolveCanvasDpi(canvas, renderDpi, maxPixels);
    const plan = {
        widthPoints: canvas.widthPoints,
        heightPoints: canvas.heightPoints,
        ...resolveCanvasGrid(canvas, dpi, maxPixels),
    };
    return Object.values(plan).every((value) => Number.isFinite(value) && value > 0)
        ? { plan, cropped: 'cropped' in summary ? summary.cropped : undefined }
        : null;
}

export function resolveScanCleanupDroppedMatchWarningEventFromAccumulator(
    accumulator: IScanCleanupDocumentCanvasAccumulator,
): TScanCleanupWarningEvent | null {
    return accumulator.producedPageCount === 0 ? null : { code: 'matched-canvas-dropped' };
}

/**
 * The best matched-page rectangle a preview can honestly claim while automatic
 * layout detection is still open.
 *
 * Unknown automatic sheets are omitted instead of being guessed as either a
 * full page or a spread. Forced/manual pages are already facts. While native
 * reconciliation is open, automatic pages contribute only through the
 * dominant output-count cohort: a lone provisional single-page verdict cannot
 * resize every already-proven spread leaf onto a landscape canvas. Once the
 * caller says reconciliation is complete, every observed page speaks for
 * itself and a genuinely mixed document is measured in full.
 *
 * Final conversion deliberately does not use this helper. It waits for page
 * plans and then calls `resolveScanCleanupDocumentCanvas` over the full
 * document, whose conservative treatment of missing evidence remains the
 * fail-safe contract for direct/core callers.
 */
export function resolveScanCleanupProvisionalDocumentCanvas(
    pageSizes: readonly IPdfPageSize[],
    renderDpi: number,
    options: IScanCleanupOptions,
    layoutByPage?: TScanCleanupLayoutByPage,
    layoutEvidenceComplete = false,
    rasterMaxPixels?: number,
    pagePlanEvidenceByPage?: Partial<Record<string, IScanCleanupPagePlanEvidence>>,
): IScanCleanupDocumentCanvasPlan | null {
    if (layoutEvidenceComplete) {
        return resolveScanCleanupDocumentCanvas(pageSizes, renderDpi, options, layoutByPage, rasterMaxPixels, pagePlanEvidenceByPage);
    }
    const automaticEvidence = pageSizes.filter(
        (pageSize) =>
            !getScanCleanupPageOverride(
                options.pageOverrides,
                requirePageNumber(pageSize.pageNumber),
                options.pageOverrideDefaults,
                options.marginsMm,
            ).excluded &&
            isAutomaticLayout(options, pageSize.pageNumber) &&
            readObservedLayout(layoutByPage, pageSize.pageNumber) !== undefined,
    );
    let dominantShares: number | null = null;
    if (automaticEvidence.length > 0) {
        const firstShares = resolveSheetShares(options, automaticEvidence[0]!.pageNumber, layoutByPage);
        const counts = new Map<number, number>();
        for (const pageSize of automaticEvidence) {
            const shares = resolveSheetShares(options, pageSize.pageNumber, layoutByPage);
            counts.set(shares, (counts.get(shares) ?? 0) + 1);
        }
        dominantShares = [...counts].reduce(
            (best, candidate) => (candidate[1] > best[1] ? candidate : best),
            [firstShares, counts.get(firstShares) ?? 0],
        )[0];
    }
    const evidencedPages = pageSizes.filter((pageSize) => {
        if (!isAutomaticLayout(options, pageSize.pageNumber)) {
            return true;
        }
        return (
            dominantShares !== null &&
            readObservedLayout(layoutByPage, pageSize.pageNumber) !== undefined &&
            resolveSheetShares(options, pageSize.pageNumber, layoutByPage) === dominantShares
        );
    });
    return resolveScanCleanupDocumentCanvas(evidencedPages, renderDpi, options, layoutByPage, rasterMaxPixels, pagePlanEvidenceByPage);
}

/**
 * The rectangle one output page of this sheet is presented on: the sheet as the
 * reader sees it, divided across the outputs it is cut into. This is the
 * rectangle matched page size normalizes, because it is the paper the reader
 * ends up holding — a spread sheet produces two pages of half its width, and
 * measuring the sheet instead would leave every half on a canvas it fills only
 * halfway.
 */
export function resolveScanCleanupOutputPageRect(pageSize: IPdfPageSize, shares: number): IScanCleanupOrientedRect {
    const rect = resolveScanCleanupOrientedPageRect(pageSize);
    return {
        widthPoints: rect.widthPoints / Math.max(1, shares),
        heightPoints: rect.heightPoints,
    };
}

/**
 * Keeps the one document-wide pixel grid inside the guardrails a single page
 * has, by lowering the resolution the whole document is normalized to rather
 * than letting one oversized rectangle fail the run.
 */
function resolveCanvasDpi(canvas: IScanCleanupOrientedRect, renderDpi: number, maxPixels: number) {
    const widthPx = Math.max(1, (canvas.widthPoints / 72) * renderDpi);
    const heightPx = Math.max(1, (canvas.heightPoints / 72) * renderDpi);
    return (
        renderDpi *
        Math.min(
            1,
            Math.sqrt(maxPixels / (widthPx * heightPx)),
            SCAN_CLEANUP_MAX_DIMENSION_PX / widthPx,
            SCAN_CLEANUP_MAX_DIMENSION_PX / heightPx,
        )
    );
}

function clampCanvasPixels(exactPixels: number) {
    return Math.min(SCAN_CLEANUP_MAX_DIMENSION_PX, Math.max(1, Math.ceil(exactPixels)));
}

/**
 * The pixel grid the canvas rectangle is rendered on, rounded the way Poppler
 * rounds a page rectangle — up — and then held inside the guardrails the engine
 * enforces on it.
 *
 * `validate_canvas` rejects a grid whose area is past `maxPixels` at all, so
 * rounding up is the one step that can turn a resolution measured to fit into a
 * grid that does not: the resolution above lands the exact rectangle on the
 * budget, and two rounded-up axes carry it over by up to a row and a column.
 * The rounding is given back on the axis it inflated most, one row or column at
 * a time, until the grid is back inside the budget — for a grid that only
 * rounding pushed over, that is the row and the column rounding added. The
 * rectangle in points is not touched at all: it is the
 * paper the document is normalized to, and the grid is how finely that paper is
 * sampled.
 */
function resolveCanvasGrid(canvas: IScanCleanupOrientedRect, dpi: number, maxPixels: number) {
    const exactWidthPx = (canvas.widthPoints / 72) * dpi;
    const exactHeightPx = (canvas.heightPoints / 72) * dpi;
    let widthPx = clampCanvasPixels(exactWidthPx);
    let heightPx = clampCanvasPixels(exactHeightPx);
    while (widthPx * heightPx > maxPixels && (widthPx > 1 || heightPx > 1)) {
        const heightIsMoreRounded = heightPx - exactHeightPx >= widthPx - exactWidthPx;
        if (widthPx === 1 || (heightIsMoreRounded && heightPx > 1)) {
            heightPx -= 1;
        } else {
            widthPx -= 1;
        }
    }
    return {
        widthPx,
        heightPx,
    };
}

/**
 * The DPI represented by the pixel grid in a document-canvas plan.
 *
 * The final sidecar render reconstructs a page canvas from its physical
 * rectangle and that page's render DPI. Keeping this conversion beside the
 * planner makes the DPI used by that consumer explicit instead of allowing a
 * page's independent render plan to recreate a grid larger than the plan.
 */
export function resolveScanCleanupDocumentCanvasDpi(canvas: IScanCleanupDocumentCanvasPlan) {
    return (canvas.widthPx / canvas.widthPoints) * 72;
}

/**
 * Normalizes a page render to the grid the shared document canvas carries.
 * Low-resolution pages must be raised to this DPI as well as high-resolution
 * pages being capped; otherwise native reconstructs a different pixel grid
 * for each page from the shared physical rectangle and that page's DPI.
 * The floor is intentional: the native canvas reconstruction rounds pixel
 * dimensions, so a fractional cap could round an axis above the planned grid.
 */
export function resolveScanCleanupDocumentCanvasRenderDpi(renderDpi: number, canvas: IScanCleanupDocumentCanvasPlan | null) {
    if (canvas === null) {
        return renderDpi;
    }
    return Math.max(1, Math.floor(resolveScanCleanupDocumentCanvasDpi(canvas)));
}

/**
 * The one rectangle and pixel grid every matched output of a document is
 * normalized onto, or null when the document carries no readable geometry.
 *
 * The rectangle is an *actual* output page rectangle — the paper at least
 * three quarters of the produced pages share, or, for a genuinely mixed
 * document, the largest the document produces — chosen by area and then by width and height
 * so the same document always answers the same rectangle. A book's leaves set
 * the paper; its larger cover or fold-out is fitted down onto it instead of
 * every leaf being blown up to the cover. Independent maxima would invent a
 * rectangle no page has. Nothing grows it: margins are laid out inside it and a
 * rotation override turns that page's content within it, so neither a 5 mm
 * margin nor a quarter turn can resize a Letter document.
 *
 * The pixel grid is that rectangle at the resolution the run renders with, so
 * every page carries identical pixel dimensions at an identical DPI, and a page
 * whose paper differs is resampled to the document's visual scale instead of
 * being padded into a corner of the sheet or cropped by it.
 *
 * It is measured over the whole document rather than over the pages one run was
 * asked to clean: cleaning a selection has to produce pages that belong to the
 * same document as a full run's, so the rectangle cannot depend on the scope.
 * It is a function of the source geometry, the layouts the caller has observed
 * and the run's resolution alone, so the preview that runs before any analysis
 * and the final run that happens after it derive the identical rectangle.
 */
export function resolveScanCleanupDocumentCanvas(
    pageSizes: readonly IPdfPageSize[],
    renderDpi: number,
    options: IScanCleanupOptions,
    layoutByPage?: TScanCleanupLayoutByPage,
    rasterMaxPixels?: number,
    pagePlanEvidenceByPage?: Partial<Record<string, IScanCleanupPagePlanEvidence>>,
): IScanCleanupDocumentCanvasPlan | null {
    const accumulator = createScanCleanupDocumentCanvasAccumulator();
    for (const pageSize of pageSizes) {
        const key = String(pageSize.pageNumber);
        addScanCleanupDocumentCanvasPage(accumulator, pageSize, options, layoutByPage?.[key], pagePlanEvidenceByPage?.[key]);
    }
    return resolveScanCleanupDocumentCanvasFromAccumulator(accumulator, renderDpi, options, true, rasterMaxPixels);
}

/**
 * How much a rectangle has to grow (or shrink) to become the box it is
 * normalized onto, with its aspect ratio intact. The rectangle is a page's own
 * paper — not its cropped content — so a lower-resolution scan of the same
 * original, which the PDF carries as a physically smaller page, is enlarged to
 * the document's visual scale, and paper that already is the canvas answers
 * exactly 1.
 */
export function resolveScanCleanupCanvasFitScale(box: IScanCleanupOrientedRect, paper: IScanCleanupOrientedRect) {
    return Math.min(box.widthPoints / paper.widthPoints, box.heightPoints / paper.heightPoints);
}

// Paper that is already the canvas needs no scaling at all; anything past this
// is a real difference in the paper the scanner produced.
export const CANVAS_CONTENT_SCALE_EPSILON = 0.001;

// The lossless path never rasterizes, so its canvas grid is nominal: it exists
// only so both quality paths carry the same plan shape, and the rectangle —
// which is all the split assembler consumes — is identical either way.
export const SCAN_CLEANUP_LOSSLESS_CANVAS_GRID_DPI = 300;

/**
 * Store-backed counterpart for conversion. Read geometry in bounded chunks and
 * ask the raster source for only the same bounded window, so matched-canvas
 * planning does not recreate a document-sized page array.
 */
export async function resolveMatchedCanvasResamplePagesFromStore(input: {
    pageSizeStore: IPdfPageSizeStore;
    documentPageCount: number;
    canvas: IScanCleanupDocumentCanvasPlan | null;
    options: IScanCleanupOptions;
    rasterSource: IScanCleanupPageRasterSource;
    rasterDetectionAvailable: boolean;
    /** Each chunk's layouts, from the same decisions the canvas was built on. */
    readLayouts?: (pageNumbers: readonly TPageNumber[]) => Promise<TScanCleanupLayoutByPage>;
}) {
    const canvas = input.canvas;
    if (canvas === null || input.options.crop) {
        return [];
    }
    const resampledPages: number[] = [];
    let expectedPageNumber = 1;
    await input.pageSizeStore.forEachChunk(async (chunk) => {
        if (chunk.pageCount !== input.documentPageCount) {
            throw new Error(
                `Scan cleanup page-size store reported ${String(chunk.pageCount)} pages for ${String(input.documentPageCount)} document pages`,
            );
        }
        const pageNumbers = chunk.pages.map((pageSize) => requirePageNumber(pageSize.pageNumber));
        for (const pageNumber of pageNumbers) {
            if (pageNumber !== expectedPageNumber) {
                throw new Error(
                    `Scan cleanup page-size store returned page ${String(pageNumber)} where page ${String(expectedPageNumber)} was expected`,
                );
            }
            expectedPageNumber += 1;
        }
        const rasters = input.rasterDetectionAvailable
            ? await Promise.all(pageNumbers.map((pageNumber) => Promise.resolve(input.rasterSource.getPageRaster(pageNumber))))
            : chunk.pages.map(() => undefined);
        const layoutByPage = await input.readLayouts?.(pageNumbers);
        for (const [index, pageSize] of chunk.pages.entries()) {
            const pageNumber = pageNumbers[index]!;
            if (getScanCleanupPageOverride(input.options.pageOverrides, pageNumber).excluded) {
                continue;
            }
            const carriesRaster = !input.rasterDetectionAvailable || rasters[index] !== undefined;
            if (!carriesRaster) {
                continue;
            }
            const shares = resolveSheetShares(input.options, pageNumber, layoutByPage);
            const scale = resolveScanCleanupCanvasFitScale(canvas, resolveScanCleanupOutputPageRect(pageSize, shares));
            if (Math.abs(scale - 1) > CANVAS_CONTENT_SCALE_EPSILON) {
                resampledPages.push(pageNumber);
            }
        }
    });
    if (expectedPageNumber - 1 !== input.documentPageCount) {
        throw new Error(
            `Scan cleanup page-size store returned ${String(expectedPageNumber - 1)} pages for ${String(input.documentPageCount)} document pages`,
        );
    }
    return resampledPages;
}
