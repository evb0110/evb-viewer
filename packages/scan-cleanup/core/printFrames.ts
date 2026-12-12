import { requirePageNumber } from '@contracts/pageNumbers';
import type { IScanCleanupOptions } from '@contracts/scan-cleanup/domain';
import type { IScanCleanupPrintFrame } from '@contracts/scan-cleanup/ipc';
import type {
    IScanCleanupPlacementAnchorX,
    IScanCleanupPrintLandmarks,
    IScanCleanupSheetPoint,
    TScanCleanupPrintLandmarkKind,
} from '@contracts/scan-cleanup/nativeProtocolV3';
import { SCAN_CLEANUP_PRINT_FRAME_MAX_CANDIDATES_PER_COHORT } from '@contracts/scan-cleanup/decodeScanCleanupPlacementAnchorSummary';
import { SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS } from '@contracts/scan-cleanup/inputLimits';
import { getScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS } from '@contracts/scan-cleanup/sourceCleanupGeometryCodecs';
import {
    SCAN_CLEANUP_INK_ANCHOR_TOLERANCE_MM,
    resolveScanCleanupOutputPlacement,
    resolveScanCleanupPageLayout,
    resolveScanCleanupProducedHalves,
    type IScanCleanupInkSheet,
} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import {
    resolveScanCleanupPaperCohortKey,
    resolveScanCleanupSheetRect,
    scanCleanupPaperCohortNeighbors,
} from '@evb/scan-cleanup/core/policy/scanCleanupPaperCohort';

/**
 * The book's print frames for horizontal `ink` placement.
 *
 * Native measures each leaf's text landmarks on its upright source sheet:
 * the body's stable left and right edges, a running head's center, and the
 * frame its longest coherent lines span. A book prints its text block in one
 * frame per physical side, so the full-width leaves of each side and paper
 * cohort vote for that side's frame: its width, and where each landmark sits
 * from its center. Every leaf then places the landmark the frame recognizes
 * at that signed distance from the usable canvas midpoint. A short index thus
 * starts under the running head instead of being centered as a narrow block,
 * and a flush-right leaf aligns by its right edge.
 *
 * Reading order only sequences outputs; the physical half a leaf came from
 * decides its side, whichever direction the book reads.
 *
 * Calibration is two bounded passes over the same sheets in source order,
 * shared by stored results, preview requests, the in-memory compatibility map
 * and the CLI: a census counts each side's training leaves, then an evenly
 * spaced sample of each side, budgeted independently so neither side crowds
 * the other out, is clustered into at most two candidate frames per side and
 * paper cohort.
 */

type TScanCleanupPhysicalHalf = 'left' | 'right';

const POINTS_PER_MM = 72 / 25.4;
/** The 4 mm a reader cannot tell apart, as `ink` uses vertically. */
const FRAME_TOLERANCE_POINTS = SCAN_CLEANUP_INK_ANCHOR_TOLERANCE_MM * POINTS_PER_MM;
/** Distinct sheets that must agree before a frame speaks for its side. */
const FRAME_MIN_SHEETS = 5;
/** Coherent body rows a leaf needs to train a frame. */
const TRAINING_MIN_BODY_ROWS = 8;
/** Coherent body rows a leaf needs to consume a body-edge correction. */
const RECEIVING_MIN_BODY_ROWS = 4;
/** A training frame spans at least this share of its leaf's paper. */
const TRAINING_MIN_FRAME_SHARE = 0.55;
/** A runner-up at least this share of the winner's support is a rival. */
const RIVAL_FRAME_SHARE = 0.8;
/** A rival frame is chosen only near its own samples on the same side. */
const RIVAL_NEARBY_SHEETS = 24;
const RIVAL_NEARBY_SAMPLES = 3;
/** Each side's share of the summary's total sample budget. */
const SIDE_SAMPLE_LIMIT = Math.floor(SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_MAX_CLUSTERS / 2);
const PHYSICAL_HALVES = ['left', 'right'] as const satisfies readonly TScanCleanupPhysicalHalf[];

interface IScanCleanupPaper {
    widthPoints: number;
    heightPoints: number;
}

/** One physical leaf as calibration reads it, in points on its upright sheet. */
interface IScanCleanupPrintLeaf {
    pageNumber: number;
    half: TScanCleanupPhysicalHalf;
    paperKey: string;
    paper: IScanCleanupPaper;
    sheetWidthPoints: number;
    sheetHeightPoints: number;
    leafStartPoints: number;
    leafWidthPoints: number;
    landmarks: IScanCleanupPrintLandmarks;
    trains: boolean;
    receives: boolean;
}

/**
 * The physical leaves of a sheet that take part in horizontal `ink`. Only a
 * matched, cropped document places X, only an included `ink` output without a
 * manual box takes part, and only a physical half does: a whole sheet keeps
 * ordinary Ink X and an offcut has no facing geometry. A half kept from a
 * spread may receive its side's frame; only a spread's two leaves train it.
 */
function collectScanCleanupPrintLeaves(options: IScanCleanupOptions, sheet: IScanCleanupInkSheet): IScanCleanupPrintLeaf[] {
    const evidence = sheet.evidence;
    if (!options.matchPageSize || !options.crop || evidence === undefined) {
        return [];
    }
    const pageNumber = requirePageNumber(sheet.pageNumber);
    const pageOverride = getScanCleanupPageOverride(options.pageOverrides, pageNumber, options.pageOverrideDefaults, options.marginsMm);
    const displayed = resolveScanCleanupSheetRect(sheet.metadata);
    if (
        pageOverride.excluded ||
        displayed === null ||
        !(displayed.widthPoints > 0 && displayed.heightPoints > 0) ||
        // Landmarks measured under another turn of the page are stale.
        (evidence.rotationDegrees !== undefined && evidence.rotationDegrees !== pageOverride.rotationDegrees)
    ) {
        return [];
    }
    const quarterTurned = pageOverride.rotationDegrees === 90 || pageOverride.rotationDegrees === 270;
    const paper = quarterTurned ? { widthPoints: displayed.heightPoints, heightPoints: displayed.widthPoints } : displayed;
    const layout = resolveScanCleanupPageLayout(options.layoutMode, pageOverride.layoutOverride);
    const produced = resolveScanCleanupProducedHalves(options, pageOverride, sheet);
    const offcut = layout === 'auto' && pageOverride.manualSplit === null && sheet.layoutClassification === 'page-with-offcut';
    const keptHalf = layout === 'keep-left' || layout === 'keep-right';
    // An unclassified automatic sheet may still print whole; it is no spread yet.
    const spread = !offcut && !keptHalf && !produced.includes('full') && produced.includes('left') && produced.includes('right');
    if (offcut || (!spread && !keptHalf)) {
        return [];
    }
    // The cut that bounds both leaves: an operator's cut, else the certified
    // automatic cut and the boundaries it sealed.
    const manualCut = pageOverride.manualSplit?.xNormalized;
    const cut = manualCut ?? evidence.automaticSplit?.xNormalized;
    if (cut === undefined) {
        return [];
    }
    const sealed = manualCut === undefined ? evidence.sourceCleanupGeometry?.leafBoundaries : undefined;
    const leftEnd = (sealed?.leftEndXNormalized ?? cut) * paper.widthPoints;
    const rightStart = (sealed?.rightStartXNormalized ?? cut) * paper.widthPoints;
    const leaves: IScanCleanupPrintLeaf[] = [];
    for (const half of PHYSICAL_HALVES) {
        const landmarks = evidence.outputs[half]?.printLandmarks;
        if (
            !produced.includes(half) ||
            landmarks === undefined ||
            resolveScanCleanupOutputPlacement(options.pageAlignment, pageOverride, half) !== 'ink' ||
            // A manual box controls the crop, and its half keeps ordinary X.
            pageOverride.manualContentBoxes?.[half] !== undefined
        ) {
            continue;
        }
        const leafStartPoints = half === 'left' ? 0 : rightStart;
        const leafWidthPoints = (half === 'left' ? leftEnd : paper.widthPoints) - leafStartPoints;
        if (!(leafWidthPoints > 0)) {
            continue;
        }
        const frame = landmarks.estimatedFrame;
        const frameWidthPoints = frame === undefined ? 0 : (frame.rightXNormalized - frame.leftXNormalized) * paper.widthPoints;
        leaves.push({
            pageNumber,
            half,
            paperKey: resolveScanCleanupPaperCohortKey(paper),
            paper,
            sheetWidthPoints: paper.widthPoints,
            sheetHeightPoints: paper.heightPoints,
            leafStartPoints,
            leafWidthPoints,
            landmarks,
            trains:
                spread &&
                landmarks.bodyRows >= TRAINING_MIN_BODY_ROWS &&
                frameWidthPoints > 0 &&
                (landmarks.bodyLeft !== undefined || landmarks.bodyRight !== undefined),
            receives: landmarks.bodyRows >= RECEIVING_MIN_BODY_ROWS,
        });
    }
    return leaves;
}

/** How many training leaves each side holds, counted in the first pass. */
export interface IScanCleanupPrintFrameCensus {
    left: number;
    right: number;
}

export function createScanCleanupPrintFrameCensus(): IScanCleanupPrintFrameCensus {
    return {
        left: 0,
        right: 0,
    };
}

export function countScanCleanupPrintFrameSheet(
    census: IScanCleanupPrintFrameCensus,
    options: IScanCleanupOptions,
    sheet: IScanCleanupInkSheet,
) {
    for (const leaf of collectScanCleanupPrintLeaves(options, sheet)) {
        if (leaf.trains) {
            census[leaf.half] += 1;
        }
    }
}

interface IFrameSampleLandmark {
    leafXPoints: number;
    offsetPoints: number;
}

interface IFrameSample {
    pageNumber: number;
    half: TScanCleanupPhysicalHalf;
    paperKey: string;
    paper: IScanCleanupPaper;
    widthPoints: number;
    leafWidthPoints: number;
    bodyLeft?: IFrameSampleLandmark;
    bodyRight?: IFrameSampleLandmark;
    headCenter?: IFrameSampleLandmark & { yPoints: number };
}

interface ISideSampler {
    targets: ReadonlySet<number>;
    ordinal: number;
}

/** The second pass: an evenly spaced, bounded sample of each side's training leaves. */
export interface IScanCleanupPrintFrameSampler {
    sides: Record<TScanCleanupPhysicalHalf, ISideSampler>;
    samples: IFrameSample[];
}

function evenlySpacedOrdinals(count: number, limit: number) {
    const taken = Math.min(limit, count);
    if (taken <= 1) {
        return new Set(taken === 0 ? [] : [0]);
    }
    return new Set(Array.from({ length: taken }, (_, index) => Math.floor((index * (count - 1)) / (taken - 1))));
}

export function createScanCleanupPrintFrameSampler(census: IScanCleanupPrintFrameCensus): IScanCleanupPrintFrameSampler {
    return {
        sides: {
            left: {
                targets: evenlySpacedOrdinals(census.left, SIDE_SAMPLE_LIMIT),
                ordinal: 0,
            },
            right: {
                targets: evenlySpacedOrdinals(census.right, SIDE_SAMPLE_LIMIT),
                ordinal: 0,
            },
        },
        samples: [],
    };
}

function toFrameSample(leaf: IScanCleanupPrintLeaf): IFrameSample | null {
    const frame = leaf.landmarks.estimatedFrame;
    if (frame === undefined) {
        return null;
    }
    const centerPoints = ((frame.leftXNormalized + frame.rightXNormalized) / 2) * leaf.sheetWidthPoints;
    const landmark = (point: IScanCleanupSheetPoint | undefined) =>
        point === undefined
            ? undefined
            : {
                  leafXPoints: point.xNormalized * leaf.sheetWidthPoints - leaf.leafStartPoints,
                  offsetPoints: point.xNormalized * leaf.sheetWidthPoints - centerPoints,
              };
    const bodyLeft = landmark(leaf.landmarks.bodyLeft);
    const bodyRight = landmark(leaf.landmarks.bodyRight);
    const head = landmark(leaf.landmarks.headCenter);
    return {
        pageNumber: leaf.pageNumber,
        half: leaf.half,
        paperKey: leaf.paperKey,
        paper: leaf.paper,
        widthPoints: (frame.rightXNormalized - frame.leftXNormalized) * leaf.sheetWidthPoints,
        leafWidthPoints: leaf.leafWidthPoints,
        ...(bodyLeft === undefined ? {} : { bodyLeft }),
        ...(bodyRight === undefined ? {} : { bodyRight }),
        ...(head === undefined || leaf.landmarks.headCenter === undefined
            ? {}
            : {
                  headCenter: {
                      ...head,
                      yPoints: leaf.landmarks.headCenter.yNormalized * leaf.sheetHeightPoints,
                  },
              }),
    };
}

/** Sheets must arrive in the census's order. */
export function addScanCleanupPrintFrameSheet(
    sampler: IScanCleanupPrintFrameSampler,
    options: IScanCleanupOptions,
    sheet: IScanCleanupInkSheet,
) {
    for (const leaf of collectScanCleanupPrintLeaves(options, sheet)) {
        if (!leaf.trains) {
            continue;
        }
        const side = sampler.sides[leaf.half];
        if (side.targets.has(side.ordinal)) {
            const sample = toFrameSample(leaf);
            if (sample !== null) {
                sampler.samples.push(sample);
            }
        }
        side.ordinal += 1;
    }
}

/** The lower median of a nonempty list. */
function lowerMedian(values: readonly number[]) {
    const sorted = [...values].sort((left, right) => left - right);
    return sorted[(sorted.length - 1) >> 1]!;
}

/**
 * The largest set of values within the tolerance of each other: the densest
 * window over the sorted values, the narrower on a tie, the lower on a tie of
 * both. Returns the indexes into `values` of its members.
 */
function densestWindow(values: readonly number[]) {
    const order = values
        .map((value, index) => ({ value, index }))
        .sort((left, right) => left.value - right.value || left.index - right.index);
    let best = { start: 0, end: 0 };
    let start = 0;
    for (let end = 1; end <= order.length; end += 1) {
        while (order[end - 1]!.value - order[start]!.value > FRAME_TOLERANCE_POINTS) {
            start += 1;
        }
        const size = end - start;
        const bestSize = best.end - best.start;
        const span = order[end - 1]!.value - order[start]!.value;
        const bestSpan = bestSize === 0 ? Number.POSITIVE_INFINITY : order[best.end - 1]!.value - order[best.start]!.value;
        if (size > bestSize || (size === bestSize && span < bestSpan)) {
            best = { start, end };
        }
    }
    return order.slice(best.start, best.end).map((entry) => entry.index);
}

function* toleranceWindows<T>(entries: readonly T[], coordinate: (entry: T) => number) {
    for (const lower of new Set(entries.map(coordinate))) {
        yield entries.filter((entry) => coordinate(entry) >= lower && coordinate(entry) <= lower + FRAME_TOLERANCE_POINTS);
    }
}

function agreeingLandmarks<T extends IFrameSampleLandmark>(observed: readonly T[], y?: (landmark: T) => number) {
    let best: T[] = [];
    for (const xWindow of toleranceWindows(observed, (landmark) => landmark.leafXPoints)) {
        const windows = y === undefined ? [xWindow] : toleranceWindows(xWindow, y);
        for (const window of windows) {
            if (window.length <= best.length) {
                continue;
            }
            const agreed = densestWindow(window.map((landmark) => landmark.offsetPoints)).map((index) => window[index]!);
            if (agreed.length > best.length) {
                best = agreed;
            }
        }
    }
    return best;
}

function fitFrameLandmark<TKind extends 'bodyLeft' | 'bodyRight' | 'headCenter'>(
    members: readonly IFrameSample[],
    kind: TKind,
    y?: (landmark: NonNullable<IFrameSample[TKind]>) => number,
) {
    const observed = members.flatMap((member): Array<NonNullable<IFrameSample[TKind]>> => {
        const landmark = member[kind];
        return landmark === undefined ? [] : [landmark];
    });
    if (observed.length < FRAME_MIN_SHEETS) {
        return undefined;
    }
    const window = agreeingLandmarks(observed, y);
    if (window.length < FRAME_MIN_SHEETS) {
        return undefined;
    }
    const offsets = window.map((landmark) => landmark.offsetPoints);
    return {
        leafXPoints: Math.max(0, lowerMedian(window.map((landmark) => landmark.leafXPoints))),
        offsetPoints: lowerMedian(offsets),
        support: window.length,
        spreadPoints: Math.max(...offsets) - Math.min(...offsets),
        window,
    };
}

function fitFrame(members: readonly IFrameSample[], paper: IScanCleanupPaper): IScanCleanupPrintFrame | null {
    const first = members[0];
    if (
        first === undefined ||
        members.length < FRAME_MIN_SHEETS ||
        paper.widthPoints > SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS ||
        paper.heightPoints > SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS
    ) {
        return null;
    }
    const bodyLeft = fitFrameLandmark(members, 'bodyLeft');
    const bodyRight = fitFrameLandmark(members, 'bodyRight');
    if (bodyLeft === undefined && bodyRight === undefined) {
        return null;
    }
    const head = fitFrameLandmark(members, 'headCenter', (landmark) => landmark.yPoints);
    const project = (landmark: IFrameSampleLandmark & { support: number; spreadPoints: number }) => ({
        leafXPoints: landmark.leafXPoints,
        offsetPoints: landmark.offsetPoints,
        support: landmark.support,
        spreadPoints: landmark.spreadPoints,
    });
    if (bodyLeft !== undefined && bodyRight !== undefined && bodyLeft.offsetPoints > bodyRight.offsetPoints) {
        return null;
    }
    const frame: IScanCleanupPrintFrame = {
        half: first.half,
        paperWidthPoints: paper.widthPoints,
        paperHeightPoints: paper.heightPoints,
        widthPoints: lowerMedian(members.map((member) => member.widthPoints)),
        ...(bodyLeft === undefined ? {} : { bodyLeft: project(bodyLeft) }),
        ...(bodyRight === undefined ? {} : { bodyRight: project(bodyRight) }),
        ...(head === undefined
            ? {}
            : {
                  headCenter: {
                      ...project(head),
                      yPoints: Math.max(0, lowerMedian(head.window.map((landmark) => landmark.yPoints))),
                  },
              }),
        pageNumbers: members.map((member) => member.pageNumber).sort((left, right) => left - right),
    };
    const offsets = [frame.bodyLeft?.offsetPoints, frame.bodyRight?.offsetPoints, frame.headCenter?.offsetPoints];
    return frame.widthPoints > 0 &&
        offsets.every((offset) => offset === undefined || Math.abs(offset) <= SCAN_CLEANUP_PLACEMENT_MAX_OFFSET_POINTS)
        ? frame
        : null;
}

/**
 * Each side and paper cohort's frames. Its training leaves are the full-width
 * ones: their estimated frame is in the upper half of the cohort's occupied
 * widths, so a narrow subsection cannot redefine the book's width. Up to two
 * disjoint frame clusters survive, the winner first.
 */
export function resolveScanCleanupPrintFrames(sampler: IScanCleanupPrintFrameSampler): IScanCleanupPrintFrame[] {
    const frames: IScanCleanupPrintFrame[] = [];
    for (const half of PHYSICAL_HALVES) {
        let ungrouped = sampler.samples.filter((sample) => sample.half === half);
        while (ungrouped.length > 0) {
            // A paper cohort can straddle a rounding boundary. Use the same
            // neighbouring cells as the canvas and choose the largest cohort first.
            let group: IFrameSample[] = [];
            let representative = ungrouped[0]!;
            for (const key of [...new Set(ungrouped.map((sample) => sample.paperKey))].sort()) {
                const neighbors = new Set(scanCleanupPaperCohortNeighbors(key));
                const compatible = ungrouped.filter((sample) => neighbors.has(sample.paperKey));
                if (compatible.length > group.length) {
                    group = compatible;
                    representative = group.find((sample) => sample.paperKey === key)!;
                }
            }
            const grouped = new Set(group);
            ungrouped = ungrouped.filter((sample) => !grouped.has(sample));
            const medianWidth = lowerMedian(group.map((sample) => sample.widthPoints));
            let remaining = group.filter(
                (sample) =>
                    sample.widthPoints + FRAME_TOLERANCE_POINTS >= medianWidth &&
                    sample.widthPoints >= TRAINING_MIN_FRAME_SHARE * sample.leafWidthPoints,
            );
            for (let candidate = 0; candidate < SCAN_CLEANUP_PRINT_FRAME_MAX_CANDIDATES_PER_COHORT; candidate += 1) {
                let members: IFrameSample[] = [];
                for (const widthWindow of toleranceWindows(remaining, (sample) => sample.widthPoints)) {
                    for (const edge of ['bodyLeft', 'bodyRight'] as const) {
                        const observed = widthWindow.flatMap((sample) => {
                            const landmark = sample[edge];
                            return landmark === undefined ? [] : [{ ...landmark, sample }];
                        });
                        const agreed = agreeingLandmarks(observed);
                        if (agreed.length > members.length) {
                            members = agreed.map(({ sample }) => sample);
                        }
                    }
                }
                const frame = fitFrame(members, representative.paper);
                if (frame === null) {
                    break;
                }
                frames.push(frame);
                const fitted = new Set(members);
                remaining = remaining.filter((sample) => !fitted.has(sample));
            }
        }
    }
    return frames;
}

interface IFrameMatch {
    landmark: TScanCleanupPrintLandmarkKind;
    source: IScanCleanupSheetPoint;
    targetOffsetPoints: number;
    support: number;
    spreadPoints: number;
    residualPoints: number;
}

const LANDMARK_RANK: Record<TScanCleanupPrintLandmarkKind, number> = {
    'body-left': 0,
    'body-right': 1,
    'head-center': 2,
};

/**
 * The landmark this leaf places by on one frame, or null when the leaf does
 * not show that frame. Each body edge is tested on its own: it matches when
 * it sits where the frame puts it on the leaf, or at the frame's distance
 * from the leaf's qualified running head. Of the matching edges, the better
 * supported frame vote wins, then the tighter one, then the closer one; an
 * exact tie takes the physical left edge. Without a matching edge, a running
 * head the frame recognizes places the leaf when the body it heads fits
 * inside that frame.
 */
function matchScanCleanupPrintFrame(frame: IScanCleanupPrintFrame, leaf: IScanCleanupPrintLeaf): IFrameMatch | null {
    const leafX = (point: IScanCleanupSheetPoint) => point.xNormalized * leaf.sheetWidthPoints - leaf.leafStartPoints;
    const head = leaf.landmarks.headCenter;
    const frameHead = frame.headCenter;
    const qualifiedHead =
        head !== undefined &&
        frameHead !== undefined &&
        Math.abs(leafX(head) - frameHead.leafXPoints) <= FRAME_TOLERANCE_POINTS &&
        Math.abs(head.yNormalized * leaf.sheetHeightPoints - frameHead.yPoints) <= FRAME_TOLERANCE_POINTS
            ? head
            : undefined;
    const matches: IFrameMatch[] = [];
    for (const [landmark, point, frameLandmark] of [
        ['body-left', leaf.landmarks.bodyLeft, frame.bodyLeft],
        ['body-right', leaf.landmarks.bodyRight, frame.bodyRight],
    ] as const) {
        if (point === undefined || frameLandmark === undefined) {
            continue;
        }
        const residuals = [Math.abs(leafX(point) - frameLandmark.leafXPoints)];
        if (qualifiedHead !== undefined && frameHead !== undefined) {
            const leafDistance = (point.xNormalized - qualifiedHead.xNormalized) * leaf.sheetWidthPoints;
            residuals.push(Math.abs(leafDistance - (frameLandmark.offsetPoints - frameHead.offsetPoints)));
        }
        const residualPoints = Math.min(...residuals);
        if (residualPoints <= FRAME_TOLERANCE_POINTS) {
            matches.push({
                landmark,
                source: point,
                targetOffsetPoints: frameLandmark.offsetPoints,
                support: frameLandmark.support,
                spreadPoints: frameLandmark.spreadPoints,
                residualPoints,
            });
        }
    }
    matches.sort(
        (left, right) =>
            right.support - left.support ||
            left.spreadPoints - right.spreadPoints ||
            left.residualPoints - right.residualPoints ||
            LANDMARK_RANK[left.landmark] - LANDMARK_RANK[right.landmark],
    );
    if (matches[0] !== undefined) {
        return matches[0];
    }
    if (qualifiedHead === undefined || frameHead === undefined) {
        return null;
    }
    const headResidual = Math.abs(leafX(qualifiedHead) - frameHead.leafXPoints);
    // A head over a centered or indented block is not evidence that the
    // block uses this frame. An independently measured extent must meet it.
    const estimated = leaf.landmarks.estimatedFrame;
    const corroborated = (
        [
            [estimated?.leftXNormalized, frame.bodyLeft],
            [estimated?.rightXNormalized, frame.bodyRight],
        ] as const
    ).some(
        ([edge, frameEdge]) =>
            edge !== undefined &&
            frameEdge !== undefined &&
            Math.abs(edge * leaf.sheetWidthPoints - leaf.leafStartPoints - frameEdge.leafXPoints) <= FRAME_TOLERANCE_POINTS,
    );
    return corroborated
        ? {
              landmark: 'head-center',
              source: qualifiedHead,
              targetOffsetPoints: frameHead.offsetPoints,
              support: frameHead.support,
              spreadPoints: frameHead.spreadPoints,
              residualPoints: headResidual,
          }
        : null;
}

/** The paper cohort a leaf shares with a frame: its own grid cell, else the nearest neighbouring cell. */
function resolveCohortFrames(frames: readonly IScanCleanupPrintFrame[], leaf: IScanCleanupPrintLeaf) {
    const neighbors = new Set(scanCleanupPaperCohortNeighbors(leaf.paperKey));
    let cohortKey: string | undefined;
    for (const frame of frames) {
        if (frame.half !== leaf.half) {
            continue;
        }
        const key = resolveScanCleanupPaperCohortKey({
            widthPoints: frame.paperWidthPoints,
            heightPoints: frame.paperHeightPoints,
        });
        if (key === leaf.paperKey) {
            cohortKey = key;
            break;
        }
        if (neighbors.has(key) && (cohortKey === undefined || key < cohortKey)) {
            cohortKey = key;
        }
    }
    return frames
        .filter(
            (frame) =>
                frame.half === leaf.half &&
                resolveScanCleanupPaperCohortKey({
                    widthPoints: frame.paperWidthPoints,
                    heightPoints: frame.paperHeightPoints,
                }) === cohortKey,
        )
        .sort((left, right) => right.pageNumbers.length - left.pageNumbers.length);
}

function hasNearbySupport(frame: IScanCleanupPrintFrame, pageNumber: number) {
    return frame.pageNumbers.filter((sample) => Math.abs(sample - pageNumber) <= RIVAL_NEARBY_SHEETS).length >= RIVAL_NEARBY_SAMPLES;
}

/**
 * The horizontal anchors of one sheet's physical leaves. A leaf without a
 * frame it uniquely matches, a sparse or centered leaf, and every output the
 * policy leaves out keep ordinary Ink X. When the side has two rival frames,
 * a leaf takes one only when it matches that frame alone and that frame was
 * sampled near it on the same side.
 */
export function resolveScanCleanupSheetPrintAnchors(
    frames: readonly IScanCleanupPrintFrame[],
    options: IScanCleanupOptions,
    sheet: IScanCleanupInkSheet,
): Partial<Record<TScanCleanupPhysicalHalf, IScanCleanupPlacementAnchorX>> {
    const anchors: Partial<Record<TScanCleanupPhysicalHalf, IScanCleanupPlacementAnchorX>> = {};
    if (frames.length === 0) {
        return anchors;
    }
    for (const leaf of collectScanCleanupPrintLeaves(options, sheet)) {
        if (!leaf.receives) {
            continue;
        }
        const [winner, runnerUp] = resolveCohortFrames(frames, leaf);
        if (winner === undefined) {
            continue;
        }
        let match: IFrameMatch | null;
        if (runnerUp !== undefined && runnerUp.pageNumbers.length >= RIVAL_FRAME_SHARE * winner.pageNumbers.length) {
            const candidates = [winner, runnerUp].flatMap((frame) => {
                const candidate = matchScanCleanupPrintFrame(frame, leaf);
                return candidate === null ? [] : [{ frame, candidate }];
            });
            const only = candidates.length === 1 ? candidates[0]! : undefined;
            match = only !== undefined && hasNearbySupport(only.frame, leaf.pageNumber) ? only.candidate : null;
        } else {
            match = matchScanCleanupPrintFrame(winner, leaf);
        }
        if (match !== null) {
            anchors[leaf.half] = {
                source: {
                    xNormalized: match.source.xNormalized,
                    yNormalized: match.source.yNormalized,
                },
                targetOffsetPoints: match.targetOffsetPoints,
                landmark: match.landmark,
            };
        }
    }
    return anchors;
}
