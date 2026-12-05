import {buildBoundedDetectionRequestFields} from '@evb/scan-cleanup/core/scanCleanupConversionPlan';
import {buildScanCleanupCliDetectionRequestFields} from '@scripts/scan-cleanup-convert';
import {describe, expect, it} from 'vitest';
import type {IScanCleanupDetectionResult, IScanCleanupOptions} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {IScanCleanupDetectionResultStore} from '@evb/scan-cleanup/core/types';
import {requirePageNumber} from '@contracts/pageNumbers';
import {
    buildScanCleanupPlacementAnchorSummary,
    resolveScanCleanupDocumentPlacementAnchors,
    resolveScanCleanupPlacementAnchorsFromResult,
    resolveScanCleanupSheetAnchorsFromSummary,
    toScanCleanupInkSheet,
} from '@evb/scan-cleanup/core/placementAnchors';
import {createScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import type {IScanCleanupPrintLandmarks} from '@contracts/scan-cleanup/nativeProtocolV3';

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'color',
    readingOrder: 'ltr',
    thickness: 0,
    crop: false,
    matchPageSize: true,
    pageAlignment: 'ink',
    marginsMm: {
        leftMm: 0,
        topMm: 0,
        rightMm: 0,
        bottomMm: 0,
    },
    despeckle: true,
    skipBlankPages: false,
    pageOverrides: {},
};

function result(pageNumber: number, yNormalized: number, heightPoints = 792): IScanCleanupDetectionResult {
    const brandedPageNumber = requirePageNumber(pageNumber);
    return {
        pageNumber: brandedPageNumber,
        classification: 'single-uncut-page',
        confidence: 1,
        cutterXPx: null,
        documentPrior: null,
        tier1Verdict: 'single-uncut-page',
        reconciled: true,
        clusterAgreement: 1,
        sourcePageMetadata: {
            pageNumber: brandedPageNumber,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 612,
            heightPoints,
            rotation: 0,
            sourceDpi: 300,
        },
        pagePlanEvidence: {
            pageNumber: brandedPageNumber,
            rotationDegrees: 0,
            layoutClassification: 'single-uncut-page',
            outputs: {
                full: {
                    contentBox: {
                        xNormalized: 0.1,
                        yNormalized,
                        widthNormalized: 0.8,
                        heightNormalized: 0.7,
                        rotationDegrees: 0,
                    },
                },
            },
        },
    };
}

function resultStore(records: readonly IScanCleanupDetectionResult[]): IScanCleanupDetectionResultStore {
    return {
        pageCount: records.length,
        resultCount: records.length,
        append: async () => undefined,
        replace: async () => undefined,
        getPage: async (pageNumber) => records[pageNumber - 1],
        readRange: async (firstPageNumber, lastPageNumberExclusive) => records.slice(firstPageNumber - 1, lastPageNumberExclusive - 1),
        forEachChunk: async (onChunk) => {
            for (let firstPageNumber = 1; firstPageNumber <= records.length; firstPageNumber += 1_024) {
                const chunk = records.slice(firstPageNumber - 1, firstPageNumber + 1_023);
                await onChunk(chunk, firstPageNumber);
            }
        },
        close: async () => undefined,
    };
}

describe('scan-cleanup bounded ink placement summary', () => {
    it('recomputes current-option calibration at the 1,024/1,025 boundary with mixed sheets', async () => {
        const records = Array.from({length: 1_025}, (_, index) => {
            const pageNumber = index + 1;
            return result(pageNumber, pageNumber === 1 ? 0.1 : 0.2, pageNumber === 512 ? 396 : 792);
        });

        const initial = await buildScanCleanupPlacementAnchorSummary({
            options,
            resultStore: resultStore(records),
            signal: new AbortController().signal,
            identity: {
                documentRevision: 'revision-boundary',
                detectionSignature: 'detection-boundary',
                calibrationSignature: 'calibration-initial',
            },
        });

        expect(initial.sampleCount).toBe(1_025);
        expect(initial.referenceHeightPoints).toBe(792);
        expect(initial.topEdgeNormalized).toBeCloseTo(0.2);
        expect(resolveScanCleanupSheetAnchorsFromSummary(initial, {full: 0.2}).full).toEqual({yNormalized: 0});

        const currentOptions = structuredClone(options);
        currentOptions.pageOverrides['1'] = {
            rotationDegrees: 0,
            layoutOverride: 'auto',
            excluded: true,
            manualSplit: null,
        };
        currentOptions.pageOverrides['2'] = {
            rotationDegrees: 0,
            layoutOverride: 'auto',
            excluded: false,
            manualSplit: null,
            manualContentBoxes: {
                full: {
                    xNormalized: 0.1,
                    yNormalized: 0.3,
                    widthNormalized: 0.8,
                    heightNormalized: 0.7,
                    rotationDegrees: 0,
                },
            },
        };
        currentOptions.pageOverrides['3'] = {
            rotationDegrees: 0,
            layoutOverride: 'auto',
            excluded: false,
            manualSplit: null,
            placementOverrides: {full: 'top-center'},
        };
        const current = await buildScanCleanupPlacementAnchorSummary({
            options: currentOptions,
            resultStore: resultStore(records),
            signal: new AbortController().signal,
            identity: {
                documentRevision: 'revision-boundary',
                detectionSignature: 'detection-boundary',
                calibrationSignature: 'calibration-current-options',
            },
        });

        expect(current.sampleCount).toBe(1_023);
        expect(current.topEdgeNormalized).toBeCloseTo(0.2);
        expect(resolveScanCleanupSheetAnchorsFromSummary(current, {full: 0.2}).full).toEqual({yNormalized: 0});
        expect(resolveScanCleanupSheetAnchorsFromSummary(current, {full: 0.3}).full).toEqual({yNormalized: expect.closeTo(0.1)});
        expect(current.identity.calibrationSignature).toBe('calibration-current-options');
    });

    it('prints two leaves whose ink agrees at one height when it sits below the running heads', async () => {
        // The shape of a scanned book's front matter: running heads with a
        // shoulder above and a tail below, and a title opening whose two leaves
        // start 0.5 mm apart, a few millimetres under the tail. The 4 mm
        // tolerance is 0.0143 of this sheet.
        const tops = [0.0597, 0.058, 0.03, ...Array.from({length: 30}, () => 0.04), 0.045];
        const records = tops.map((top, index) => result(index + 1, top));

        const summary = await buildScanCleanupPlacementAnchorSummary({
            options,
            resultStore: resultStore(records),
            signal: new AbortController().signal,
            identity: {
                documentRevision: 'revision-title-opening',
                detectionSignature: 'detection-title-opening',
                calibrationSignature: 'calibration-title-opening',
            },
        });

        const verso = resolveScanCleanupSheetAnchorsFromSummary(summary, {full: 0.0597}).full?.yNormalized;
        const recto = resolveScanCleanupSheetAnchorsFromSummary(summary, {full: 0.058}).full?.yNormalized;
        expect(verso).toBe(recto);
        expect(recto).toBeCloseTo(0.018, 10);
        expect(resolveScanCleanupSheetAnchorsFromSummary(summary, {full: 0.04}).full).toEqual({yNormalized: 0});
    });

    it('measures ink against the leaves a taller cover would otherwise outgrow', async () => {
        // The matched canvas is the leaves' paper, so ink anchors must be
        // fractions of the leaf height: measured against the cover, every
        // leaf's ink would land higher than it was measured.
        const records = Array.from({length: 40}, (_, index) => {
            const pageNumber = index + 1;
            return result(pageNumber, 0.2, pageNumber === 1 ? 1_100 : 792);
        });

        const summary = await buildScanCleanupPlacementAnchorSummary({
            options,
            resultStore: resultStore(records),
            signal: new AbortController().signal,
            identity: {
                documentRevision: 'revision-cover',
                detectionSignature: 'detection-cover',
                calibrationSignature: 'calibration-cover',
            },
        });

        expect(summary.referenceHeightPoints).toBe(792);
    });

    it('places early, middle, and late pages of a 20,001-page result store from bounded calibration', async () => {
        const records = Array.from({length: 20_001}, (_, index) => {
            const pageNumber = index + 1;
            const yNormalized = pageNumber === 10_001 ? 0.3 : pageNumber === 20_001 ? 0.2 : 0.1;
            return result(pageNumber, yNormalized);
        });

        const summary = await buildScanCleanupPlacementAnchorSummary({
            options,
            resultStore: resultStore(records),
            signal: new AbortController().signal,
            identity: {
                documentRevision: 'revision-1',
                detectionSignature: 'detection-1',
                calibrationSignature: 'calibration-1',
            },
        });

        expect(summary.sampleCount).toBe(20_001);
        expect(summary.referenceHeightPoints).toBe(792);
        expect(summary.topEdgeNormalized).toBeCloseTo(0.1);
        expect(summary.clusters.length).toBeLessThanOrEqual(256);
        expect(resolveScanCleanupSheetAnchorsFromSummary(summary, {full: 0.1}).full).toEqual({yNormalized: 0});
        expect(resolveScanCleanupSheetAnchorsFromSummary(summary, {full: 0.3}).full).toEqual({yNormalized: expect.closeTo(0.2)});
        expect(resolveScanCleanupSheetAnchorsFromSummary(summary, {full: 0.2}).full).toEqual({yNormalized: expect.closeTo(0.1)});
    });
});

const facingOptions: IScanCleanupOptions = {
    ...options,
    crop: true,
    marginsMm: {leftMm: 9, rightMm: 2, topMm: 5, bottomMm: 5},
};

function landmarks(left: number, right: number, head: number, overrides?: Partial<IScanCleanupPrintLandmarks>): IScanCleanupPrintLandmarks {
    return {
        bodyRows: 14,
        leftSupport: 12,
        rightSupport: 12,
        bodyLeft: {xNormalized: left, yNormalized: 0.34},
        bodyRight: {xNormalized: right, yNormalized: 0.34},
        headCenter: {xNormalized: head, yNormalized: 0.1},
        estimatedFrame: {leftXNormalized: left, rightXNormalized: right},
        ...overrides,
    };
}

const leftBody = landmarks(0.075, 0.435, 0.255);
const rightBody = landmarks(0.565, 0.925, 0.745);

function spread(
    pageNumber: number,
    left: IScanCleanupPrintLandmarks,
    {right = rightBody, width = 800, top = 0.09}: {right?: IScanCleanupPrintLandmarks; width?: number; top?: number} = {},
): IScanCleanupDetectionResult {
    const base = result(pageNumber, top, 600);
    const box = base.pagePlanEvidence!.outputs.full!.contentBox!;
    return {
        ...base,
        classification: 'two-page-spread',
        tier1Verdict: 'two-page-spread',
        sourcePageMetadata: {...base.sourcePageMetadata!, widthPoints: width},
        pagePlanEvidence: {
            ...base.pagePlanEvidence!,
            layoutClassification: 'two-page-spread',
            automaticSplit: {xNormalized: 0.5, rotationDegrees: 0},
            outputs: {
                left: {contentBox: {...box, xNormalized: 0.05, widthNormalized: 0.4}, printLandmarks: left},
                right: {contentBox: {...box, xNormalized: 0.55, widthNormalized: 0.4, yNormalized: top + 0.004}, printLandmarks: right},
            },
        },
    };
}

function calibrate(records: IScanCleanupDetectionResult[], currentOptions = facingOptions) {
    return buildScanCleanupPlacementAnchorSummary({
        options: currentOptions,
        resultStore: resultStore(records),
        signal: new AbortController().signal,
        identity: {documentRevision: 'fixture', detectionSignature: 'facing', calibrationSignature: 'ink'},
    });
}

describe('facing print-frame calibration', () => {
    it('separates equal-width frames by their edge geometry and credits only the supporting sheets', async () => {
        const shifted = landmarks(0.115, 0.475, 0.295);
        const records = [
            ...Array.from({length: 5}, (_, index) => spread(index + 1, leftBody)),
            ...Array.from({length: 5}, (_, index) => spread(index + 11, shifted)),
            spread(12_000, shifted),
        ];
        const summary = await calibrate(records);
        const leftFrames = summary.printFrames?.filter((frame) => frame.half === 'left');
        expect(leftFrames?.map((frame) => frame.pageNumbers)).toEqual([
            [11, 12, 13, 14, 15, 12_000],
            [1, 2, 3, 4, 5],
        ]);
        expect(resolveScanCleanupPlacementAnchorsFromResult(summary, facingOptions, records[0]!).left?.x).toMatchObject({
            landmark: 'body-left',
            source: leftBody.bodyLeft,
        });
        expect(resolveScanCleanupPlacementAnchorsFromResult(summary, facingOptions, records.at(-1)!).left?.x).toBeUndefined();
    });

    it('requires a head to match both source axes and corroborates a head-only anchor with an independent edge', async () => {
        const records = Array.from({length: 6}, (_, index) => spread(index + 1, leftBody));
        const summary = await calibrate(records);
        const resolve = (leaf: IScanCleanupPrintLandmarks) =>
            resolveScanCleanupPlacementAnchorsFromResult(summary, facingOptions, spread(7, leaf)).left?.x;
        expect(resolve(landmarks(0.115, 0.25, 0.295))).toBeUndefined();
        expect(resolve(landmarks(0.099, 0.25, 0.268, {headCenter: {xNormalized: 0.268, yNormalized: 0.14}}))).toBeUndefined();
        expect(resolve(landmarks(0.155, 0.335, 0.255))).toBeUndefined();

        const {bodyLeft: _missing, ...weakLeftEdge} = landmarks(0.075, 0.25, 0.255);
        expect(resolve(weakLeftEdge)).toMatchObject({landmark: 'head-center', source: weakLeftEdge.headCenter});
    });

    it('keeps five complete leaves even when half the book is a narrow index and its paper straddles a rounding boundary', async () => {
        const paper = 1.01 ** 672.5;
        const records = Array.from({length: 10}, (_, index) =>
            spread(index + 1, landmarks(0.075, index < 5 ? 0.355 + 0.001 * index : 0.23, 0.215), {
                width: paper + (index % 2 === 0 ? 0.02 : -0.02),
            }),
        );
        records.push(spread(11, landmarks(0.2, 0.4, 0.3), {width: paper * 1.1}));
        const summary = await calibrate(records);
        const left = summary.printFrames?.filter((frame) => frame.half === 'left');
        expect(left?.map((frame) => frame.pageNumbers)).toEqual([[1, 2, 3, 4, 5]]);
        expect(resolveScanCleanupPlacementAnchorsFromResult(summary, facingOptions, records[7]!).left?.x?.landmark).toBe('body-left');
        expect(resolveScanCleanupPlacementAnchorsFromResult(summary, facingOptions, records[10]!).left?.x).toBeUndefined();
    });

    it('fits narrow left and right edges on their physical sides and excludes sparse, manual, blank, and fixed-placement leaves', async () => {
        const records = Array.from({length: 6}, (_, index) => spread(index + 1, leftBody));
        const summary = await calibrate(records);
        const narrow = spread(7, landmarks(0.075, 0.235, 0.255), {right: landmarks(0.765, 0.925, 0.745)});
        const anchors = resolveScanCleanupPlacementAnchorsFromResult(summary, facingOptions, narrow);
        expect(anchors.left?.x?.landmark).toBe('body-left');
        expect(anchors.right?.x?.landmark).toBe('body-right');
        expect(resolveScanCleanupPlacementAnchorsFromResult(summary, {...facingOptions, readingOrder: 'rtl'}, narrow)).toEqual(anchors);

        const centeredPlate = spread(8, landmarks(0.22, 0.28, 0.25, {bodyRows: 0}));
        expect(resolveScanCleanupPlacementAnchorsFromResult(summary, facingOptions, centeredPlate).left?.x).toBeUndefined();
        const edited: IScanCleanupOptions = {
            ...facingOptions,
            pageOverrides: {
                '7': {
                    ...createScanCleanupPageOverride(),
                    placementOverrides: {right: 'bottom-right'},
                    manualContentBoxes: {left: narrow.pagePlanEvidence!.outputs.left!.contentBox!},
                },
            },
        };
        const editedAnchors = resolveScanCleanupPlacementAnchorsFromResult(summary, edited, narrow);
        expect(editedAnchors.left?.yNormalized).toBeDefined();
        expect(editedAnchors.left?.x).toBeUndefined();
        expect(editedAnchors.right).toBeUndefined();

        const kept = {...facingOptions, pageOverrides: {'7': {...createScanCleanupPageOverride(), layoutOverride: 'keep-right' as const}}};
        const keptAnchors = resolveScanCleanupPlacementAnchorsFromResult(summary, kept, narrow);
        expect(keptAnchors.left).toBeUndefined();
        expect(keptAnchors.right?.x).toEqual(anchors.right?.x);
        const {pagePlanEvidence: _evidence, ...noEvidence} = narrow;
        expect(resolveScanCleanupPlacementAnchorsFromResult(summary, facingOptions, noEvidence)).toEqual({});
    });

    it('resolves both axes identically from a bounded 190-spread summary and permuted in-memory arrivals', async () => {
        const records = Array.from({length: 190}, (_, index) =>
            spread(index + 1, leftBody, {
                top: index % 7 === 0 ? 0.2 : 0.1 + (index % 11) * 0.002,
            }),
        );
        const summary = await calibrate(records);
        expect(summary.sampleCount).toBe(380);
        const inMemory = resolveScanCleanupDocumentPlacementAnchors(facingOptions, records.toReversed().map(toScanCleanupInkSheet));
        for (const record of records) {
            const fromSummary = resolveScanCleanupPlacementAnchorsFromResult(summary, facingOptions, record);
            expect(inMemory.get(record.pageNumber)).toEqual(fromSummary);
        }
        const cli = buildScanCleanupCliDetectionRequestFields({results: records}, facingOptions);
        expect(cli.placementAnchorsByPage).toEqual(Object.fromEntries(inMemory));
        const pageNumbers = [63, 64, 65, 129, 190];
        const explicitRight = {yNormalized: 0.25};
        const bounded = buildBoundedDetectionRequestFields(
            {
                options: facingOptions,
                sourcePdfPath: '/tmp/facing.pdf',
                outputPdfPath: '/tmp/facing-cleaned.pdf',
                placementAnchorSummary: summary,
                placementAnchorsByPage: {'65': {right: explicitRight}},
            },
            pageNumbers.map((pageNumber) => records[pageNumber - 1]!),
            pageNumbers,
        );
        for (const sourcePage of pageNumbers) {
            expect(bounded.placementAnchorsByPage?.[sourcePage]).toEqual(
                sourcePage === 65 ? {...inMemory.get(sourcePage), right: explicitRight} : inMemory.get(sourcePage),
            );
        }
        const lowerSpread = inMemory.get(1)!;
        expect(lowerSpread.right!.yNormalized! - lowerSpread.left!.yNormalized!).toBeCloseTo(0.004, 10);
    });
});
