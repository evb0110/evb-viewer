import { resolveScanCleanupDocumentPlacementAnchors } from '@evb/scan-cleanup/core/placementAnchors';
import * as v from 'valibot';
import { describe, expect, it } from 'vitest';
import type {
    IScanCleanupOptions,
    IScanCleanupPageOverride,
    TScanCleanupLayoutClassification,
    TScanCleanupOutputHalf,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { SCAN_CLEANUP_PLACEMENT_ANCHORS_SCHEMA } from '@contracts/scan-cleanup/ipcRequestCodecs';
import { requirePageNumber } from '@contracts/pageNumbers';
import {
    createScanCleanupDetectionSignature,
    createScanCleanupPlacementAnchorCalibrationSignature,
} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import {
    attachScanCleanupPageOverrideDefaults,
    createScanCleanupPageOverride,
    getScanCleanupPageOverride,
    setScanCleanupPageOverride,
} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    collectScanCleanupSheetInkTops,
    estimateScanCleanupOutputPages,
    resolveScanCleanupPlacementAnchors,
    type IScanCleanupInkSheet,
} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';

describe('scan cleanup page overrides', () => {
    it('keeps detection settings stable across an options serialization boundary', () => {
        const options: IScanCleanupOptions = {
            preserveOriginalQuality: false,
            layoutMode: 'auto',
            outputMode: 'bw',
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'top-center',
            marginsMm: {
                leftMm: 5,
                topMm: 5,
                rightMm: 5,
                bottomMm: 5,
            },
            despeckle: true,
            readingOrder: 'ltr',
            skipBlankPages: false,
            pageOverrides: {},
            pageOverrideDefaults: createScanCleanupPageOverride({ excluded: true }),
        };
        const serializedOptions = JSON.parse(JSON.stringify(options)) as IScanCleanupOptions;

        expect(createScanCleanupDetectionSignature(serializedOptions)).toBe(createScanCleanupDetectionSignature(options));
        expect(options.pageOverrides).toEqual({});
    });

    it('reuses detection for physical Ink edits and reading order, and rebuilds calibration for a per-half edit', () => {
        const options: IScanCleanupOptions = {
            preserveOriginalQuality: false,
            layoutMode: 'auto',
            outputMode: 'bw',
            readingOrder: 'ltr',
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'ink',
            marginsMm: { leftMm: 8, rightMm: 2, topMm: 5, bottomMm: 4 },
            skipBlankPages: false,
            pageOverrides: {},
        };
        const rtl = { ...options, readingOrder: 'rtl' as const };
        const edited = {
            ...rtl,
            pageOverrides: { '1': createScanCleanupPageOverride({ placementOverrides: { right: 'top-right' } }) },
        };
        expect(createScanCleanupDetectionSignature(rtl)).toBe(createScanCleanupDetectionSignature(options));
        expect(createScanCleanupDetectionSignature(edited)).toBe(createScanCleanupDetectionSignature(options));
        expect(createScanCleanupPlacementAnchorCalibrationSignature(rtl)).toBe(
            createScanCleanupPlacementAnchorCalibrationSignature(options),
        );
        expect(createScanCleanupPlacementAnchorCalibrationSignature(edited)).not.toBe(
            createScanCleanupPlacementAnchorCalibrationSignature(options),
        );
    });

    it('identifies all-pages defaults even when no page has a sparse entry', () => {
        const detectionOptions = (pageOverrideDefaults: IScanCleanupPageOverride): IScanCleanupOptions => ({
            preserveOriginalQuality: false,
            layoutMode: 'auto',
            outputMode: 'bw',
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'ink',
            marginsMm: {
                leftMm: 5,
                topMm: 5,
                rightMm: 5,
                bottomMm: 5,
            },
            readingOrder: 'ltr',
            skipBlankPages: false,
            pageOverrides: {},
            pageOverrideDefaults,
        });
        const zeroRotation = detectionOptions(createScanCleanupPageOverride());
        const ninetyRotation = detectionOptions(createScanCleanupPageOverride({ rotationDegrees: 90 }));
        const manualSplit = detectionOptions(
            createScanCleanupPageOverride({
                manualSplit: {
                    xNormalized: 0.5,
                    rotationDegrees: 0,
                },
            }),
        );
        const excluded = detectionOptions(createScanCleanupPageOverride({ excluded: true }));

        expect(createScanCleanupDetectionSignature(ninetyRotation)).not.toBe(createScanCleanupDetectionSignature(zeroRotation));
        expect(createScanCleanupDetectionSignature(manualSplit)).not.toBe(createScanCleanupDetectionSignature(zeroRotation));
        expect(createScanCleanupPlacementAnchorCalibrationSignature(excluded)).not.toBe(
            createScanCleanupPlacementAnchorCalibrationSignature(detectionOptions(createScanCleanupPageOverride())),
        );
    });

    it('estimates a million-page scalar exclusion without expanding page state', () => {
        const pageOverrides = {};
        const pageOverrideDefaults = createScanCleanupPageOverride({ excluded: true });

        expect(
            estimateScanCleanupOutputPages(
                1_000_000,
                {
                    layoutMode: 'auto',
                    pageOverrides,
                    pageOverrideDefaults,
                },
                new Map(),
            ),
        ).toEqual({
            exact: true,
            outputPages: 0,
        });
        expect(Object.keys(pageOverrides)).toHaveLength(0);
    });

    it('keeps a built-in page value that differs from the all-pages default', () => {
        const overrides = {};
        attachScanCleanupPageOverrideDefaults(overrides, createScanCleanupPageOverride({ rotationDegrees: 90 }));
        setScanCleanupPageOverride(overrides, requirePageNumber(3), createScanCleanupPageOverride());
        expect(getScanCleanupPageOverride(overrides, requirePageNumber(3)).rotationDegrees).toBe(0);
        expect(getScanCleanupPageOverride(overrides, requirePageNumber(4)).rotationDegrees).toBe(90);

        setScanCleanupPageOverride(overrides, requirePageNumber(5), createScanCleanupPageOverride({ rotationDegrees: 90 }));
        expect(Object.keys(overrides)).toEqual(['3']);

        const excludedDefaults = {};
        attachScanCleanupPageOverrideDefaults(excludedDefaults, createScanCleanupPageOverride({ excluded: true }));
        setScanCleanupPageOverride(excludedDefaults, requirePageNumber(2), createScanCleanupPageOverride());
        expect(getScanCleanupPageOverride(excludedDefaults, requirePageNumber(2)).excluded).toBe(false);
        expect(getScanCleanupPageOverride(excludedDefaults, requirePageNumber(1)).excluded).toBe(true);
    });

    it('accounts exactly for exclusions and forced output counts', () => {
        const classifications = new Map([
            [1, 'two-page-spread' as const],
            [4, 'single-uncut-page' as const],
        ]);
        const pageOverrides = {
            '2': createScanCleanupPageOverride({ excluded: true }),
            '3': createScanCleanupPageOverride({ layoutOverride: 'spread' }),
            '4': createScanCleanupPageOverride({ layoutOverride: 'keep-left' }),
        };
        expect(
            estimateScanCleanupOutputPages(
                4,
                {
                    layoutMode: 'auto',
                    pageOverrides,
                },
                classifications,
            ),
        ).toEqual({
            exact: true,
            outputPages: 5,
        });
    });
});

describe('scan cleanup ink placement', () => {
    function sample(pageNumber: number, half: TScanCleanupOutputHalf, yNormalized: number) {
        return {
            pageNumber: requirePageNumber(pageNumber),
            half,
            yNormalized,
        };
    }

    function resolvedTops(samples: Array<ReturnType<typeof sample>>, tolerance: number) {
        return [...resolveScanCleanupPlacementAnchors(samples, tolerance).entries()]
            .sort(([left], [right]) => left - right)
            .map(([pageNumber, anchors]): [number, Record<string, number>] => [
                pageNumber,
                Object.fromEntries(Object.entries(anchors).map(([half, anchor]) => [half, anchor.yNormalized])),
            ]);
    }

    it('keeps every output on its own ink when paper cannot be measured (tolerance 0)', () => {
        expect(
            resolvedTops([sample(1, 'full', 0.5), sample(2, 'full', 0.5), sample(3, 'full', 0.75), sample(4, 'full', 0.625)], 0),
        ).toEqual([
            [1, { full: 0 }],
            [2, { full: 0 }],
            [3, { full: 0.25 }],
            [4, { full: 0.125 }],
        ]);
    });

    it('snaps pages that agree within the tolerance onto the cluster median', () => {
        expect(
            resolvedTops([sample(1, 'full', 0.1), sample(2, 'full', 0.12), sample(3, 'full', 0.13), sample(4, 'full', 0.4)], 0.05),
        ).toEqual([
            [1, { full: 0 }],
            [2, { full: 0 }],
            [3, { full: 0 }],
            [4, { full: expect.closeTo(0.28, 10) }],
        ]);
    });

    it('splits a run that drifts past the tolerance instead of chaining', () => {
        expect(
            resolvedTops([sample(1, 'full', 0.1), sample(2, 'full', 0.14), sample(3, 'full', 0.18), sample(4, 'full', 0.1)], 0.05),
        ).toEqual([
            [1, { full: 0 }],
            [2, { full: 0 }],
            [3, { full: expect.closeTo(0.08, 10) }],
            [4, { full: 0 }],
        ]);
    });

    it('measures every output from the top edge enough of the document shares', () => {
        // Two title-page outputs start higher than the running head every
        // other page carries. They are real ink, but they are not the book's
        // top edge: they print at the top margin and the running heads stay
        // there too, instead of every text page dropping by the difference.
        const runningHeads = Array.from({ length: 40 }, (_, index) =>
            sample(index + 3, index % 2 === 0 ? 'left' : 'right', 0.06 + (index % 3) * 0.001),
        );
        const tops = resolvedTops(
            [sample(1, 'left', 0.02), sample(1, 'right', 0.021), sample(2, 'left', 0.06), sample(2, 'right', 0.3), ...runningHeads],
            0.01,
        );
        expect(tops[0]).toEqual([
            1,
            {
                left: 0,
                right: 0,
            },
        ]);
        // The opening moves as one sheet: its recto keeps the 0.24 it was
        // scanned below its verso's running head.
        expect(tops[1]).toEqual([
            2,
            {
                left: 0,
                right: expect.closeTo(0.24, 10),
            },
        ]);
        expect(tops.slice(2).every(([, anchors]) => Object.values(anchors).every((top) => top === 0))).toBe(true);
    });

    it('clusters versos and rectos together: a book has one top margin', () => {
        expect(
            resolvedTops([sample(1, 'left', 0.1), sample(1, 'right', 0.11), sample(2, 'left', 0.3), sample(2, 'right', 0.11)], 0.02),
        ).toEqual([
            [
                1,
                {
                    left: 0,
                    right: 0,
                },
            ],
            [
                2,
                {
                    // Measured from the shared median, 0.11, not from its own verso.
                    left: expect.closeTo(0.19, 10),
                    right: 0,
                },
            ],
        ]);
    });

    it('moves a spread as one sheet when its halves fall in different clusters', () => {
        // The verso's ink joins the running heads' cluster and the recto's,
        // 0.003 lower, the next one. Snapped separately the halves would
        // print 0.035 apart; the sheet takes the better supported correction.
        const runningHeads = Array.from({ length: 20 }, (_, index) => sample(index + 2, 'full', 0.1));
        const lowerPosition = Array.from({ length: 3 }, (_, index) => sample(index + 22, 'full', 0.135));
        const tops = resolvedTops([sample(1, 'left', 0.118), sample(1, 'right', 0.121), ...runningHeads, ...lowerPosition], 0.02);
        expect(tops[0]).toEqual([
            1,
            {
                left: 0,
                right: expect.closeTo(0.003, 10),
            },
        ]);
    });

    it('keeps a spread on the canvas when its correction would carry the lower half past it', () => {
        // The verso joins the running heads and takes their correction. Applied
        // whole to a recto whose ink starts at the foot of the page, it would
        // ask for an anchor below the canvas, which a run request refuses.
        const anchors = resolveScanCleanupPlacementAnchors(
            [
                ...Array.from({ length: 20 }, (_, index) => sample(index + 2, 'full', 0)),
                ...Array.from({ length: 40 }, (_, index) => sample(index + 22, 'full', 0.11)),
                sample(1, 'left', 0.1),
                sample(1, 'right', 0.995),
            ],
            4 / 256,
        ).get(1);
        expect(v.parse(SCAN_CLEANUP_PLACEMENT_ANCHORS_SCHEMA, anchors)).toEqual({
            left: { yNormalized: expect.closeTo(0.105, 10) },
            right: { yNormalized: expect.closeTo(1, 10) },
        });
    });
});

describe('scan cleanup ink sheets', () => {
    const box = (yNormalized: number) => ({
        xNormalized: 0.1,
        yNormalized,
        widthNormalized: 0.8,
        heightNormalized: 0.1,
        rotationDegrees: 0 as const,
    });

    function sheet(
        pageNumber: number,
        layoutClassification: TScanCleanupLayoutClassification,
        tops: Partial<Record<TScanCleanupOutputHalf, number>>,
    ): IScanCleanupInkSheet {
        return {
            pageNumber,
            layoutClassification,
            evidence: {
                outputs: Object.fromEntries(Object.entries(tops).map(([half, yNormalized]) => [half, { contentBox: box(yNormalized) }])),
            },
            metadata: {
                pageNumber: requirePageNumber(pageNumber),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                sourceDpi: 300,
            },
        };
    }

    function inkOptions(pageOverrides: IScanCleanupOptions['pageOverrides']): IScanCleanupOptions {
        return {
            preserveOriginalQuality: false,
            layoutMode: 'auto',
            outputMode: 'bw',
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'ink',
            marginsMm: {
                leftMm: 5,
                topMm: 5,
                rightMm: 5,
                bottomMm: 5,
            },
            despeckle: true,
            readingOrder: 'ltr',
            skipBlankPages: false,
            pageOverrides,
        };
    }

    const distinctTops = { full: 0.15, left: 0.11, right: 0.13 };
    const distinctBoxes = { full: box(0.15), left: box(0.11), right: box(0.13) };
    const cutter = { xNormalized: 0.74, rotationDegrees: 0 as const };

    it.each([
        {
            name: 'keeps only the left box with Keep Left and a manual cutter',
            classification: 'two-page-spread',
            override: { layoutOverride: 'keep-left', manualSplit: cutter },
            expected: { left: 0.11 },
        },
        {
            name: 'keeps only the full box with Single over a spread and a manual cutter',
            classification: 'two-page-spread',
            override: { layoutOverride: 'single', manualSplit: cutter },
            expected: { full: 0.15 },
        },
        {
            name: 'uses both halves with Spread over an uncut classification and no cutter',
            classification: 'single-uncut-page',
            override: { layoutOverride: 'spread' },
            expected: { left: 0.11, right: 0.13 },
        },
        {
            name: 'uses both halves with Auto and a manual cutter over an uncut classification',
            classification: 'single-uncut-page',
            override: { manualSplit: cutter },
            expected: { left: 0.11, right: 0.13 },
        },
        {
            name: 'ignores a saved full box after detecting a spread',
            classification: 'two-page-spread',
            override: { manualContentBoxes: { full: box(0.15) } },
            expected: { left: 0.11, right: 0.13 },
        },
    ] as const)('$name', ({ classification, override, expected }) => {
        const options = inkOptions({ '1': createScanCleanupPageOverride(override) });
        expect(collectScanCleanupSheetInkTops(options, sheet(1, classification, distinctTops), 792)).toEqual(expected);
    });

    it('keeps the left box when an offcut names no output and the cutter is at 0.74', () => {
        const options = inkOptions({ '1': createScanCleanupPageOverride({ manualContentBoxes: distinctBoxes }) });
        const offcut = {
            ...sheet(1, 'page-with-offcut', {}),
            evidence: { outputs: {}, automaticSplit: cutter },
        };
        expect(collectScanCleanupSheetInkTops(options, offcut, 792)).toEqual({ left: 0.11 });
    });

    it('uses the reported offcut half ahead of the wider side of the cutter', () => {
        const entry = sheet(1, 'page-with-offcut', { full: 0.15, right: 0.13 });
        const offcut = {
            ...entry,
            evidence: { outputs: entry.evidence?.outputs ?? {}, automaticSplit: cutter },
        };
        const options = inkOptions({ '1': createScanCleanupPageOverride({ manualContentBoxes: distinctBoxes }) });
        expect(collectScanCleanupSheetInkTops(options, offcut, 792)).toEqual({ right: 0.13 });
    });

    it('uses the available manual boxes for a retained offcut with no evidence', () => {
        const options = inkOptions({ '1': createScanCleanupPageOverride({ manualContentBoxes: distinctBoxes }) });
        const offcut = { ...sheet(1, 'page-with-offcut', {}), evidence: undefined };
        expect(collectScanCleanupSheetInkTops(options, offcut, 792)).toEqual(distinctTops);
    });

    // Running heads at 0.10 and a lower position at 0.15; the 4 mm tolerance is
    // 0.0143 of the 792-point sheet, so a top at 0.11 joins the running heads.
    const book = [
        ...Array.from({ length: 30 }, (_, index) => sheet(index + 2, 'single-uncut-page', { full: 0.1 })),
        ...Array.from({ length: 3 }, (_, index) => sheet(index + 32, 'single-uncut-page', { full: 0.15 })),
    ];

    it("lets only a sheet's ink halves choose its correction", () => {
        const anchors = resolveScanCleanupDocumentPlacementAnchors(
            inkOptions({ '1': createScanCleanupPageOverride({ placementOverrides: { left: 'top-center' } }) }),
            [
                sheet(1, 'two-page-spread', {
                    left: 0.11,
                    right: 0.15,
                }),
                ...book,
            ],
        );
        expect(anchors.get(1)).toEqual({ right: { yNormalized: expect.closeTo(0.05, 10) } });
    });

    it('keeps the wider side of an offcut whose evidence names no output', () => {
        // A blank or dewarped output carries no box, so the detector reports
        // none; native keeps the side of the cutter that is wider.
        const anchors = resolveScanCleanupDocumentPlacementAnchors(
            inkOptions({
                '1': createScanCleanupPageOverride({
                    manualContentBoxes: {
                        left: box(0.11),
                        right: box(0.15),
                    },
                }),
            }),
            [
                {
                    ...sheet(1, 'page-with-offcut', {}),
                    evidence: {
                        outputs: {},
                        automaticSplit: {
                            xNormalized: 0.4,
                            rotationDegrees: 0,
                        },
                    },
                },
                ...book,
            ],
        );
        expect(anchors.get(1)).toEqual({ right: { yNormalized: expect.closeTo(0.05, 10) } });
    });

    it('places a manual box on a sheet the detector left without evidence', () => {
        const anchors = resolveScanCleanupDocumentPlacementAnchors(
            inkOptions({
                '1': createScanCleanupPageOverride({
                    layoutOverride: 'single',
                    manualContentBoxes: { full: box(0.15) },
                }),
            }),
            [
                {
                    ...sheet(1, 'single-uncut-page', {}),
                    evidence: undefined,
                },
                ...book,
            ],
        );
        expect(anchors.get(1)).toEqual({ full: { yNormalized: expect.closeTo(0.05, 10) } });
    });

    it('does not place a half the layout no longer produces', () => {
        // The left box was drawn while the sheet was a spread; keeping the
        // right half leaves it with the page, but not among the outputs.
        const anchors = resolveScanCleanupDocumentPlacementAnchors(
            inkOptions({
                '1': createScanCleanupPageOverride({
                    layoutOverride: 'keep-right',
                    manualContentBoxes: { left: box(0.11) },
                }),
            }),
            [sheet(1, 'two-page-spread', { right: 0.15 }), ...book],
        );
        expect(anchors.get(1)).toEqual({ right: { yNormalized: expect.closeTo(0.05, 10) } });
    });
});
