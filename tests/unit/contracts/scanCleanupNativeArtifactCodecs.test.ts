import * as v from 'valibot';
import {
    decodeNativeScanCleanupOutputMetadata,
    decodeNativeScanCleanupOutputMetadataJson,
    decodeNativeScanCleanupPageMetadata,
    decodeNativeScanCleanupPageMetadataJson,
    decodeNativeScanCleanupPreviewOutputMetadataJson,
    decodeNativeScanCleanupPreviewPageMetadataJson,
    decodeScanCleanupPlanAnalysisDetails,
    InvalidScanCleanupNativeArtifactError,
    validateScanCleanupAnalysisJobs,
} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import {SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES} from '@contracts/scan-cleanup/inputLimits';
import {
    MAX_SCAN_CLEANUP_WARNING_EVENTS,
    NATIVE_SCAN_CLEANUP_SPLIT_DIAGNOSTICS_SCHEMA,
    SCAN_CLEANUP_NATIVE_PROTOCOL_VERSION,
    SCAN_CLEANUP_WARNING_EVENT_CODES,
} from '@contracts/scan-cleanup/nativeProtocolV3';
import {requirePageNumber} from '@contracts/pageNumbers';
import type {INativeScanCleanupSplitDiagnosticsV3, TScanCleanupWarningEvent} from '@contracts/scan-cleanup/nativeProtocolV3';
import type {AnalysisJob} from '@contracts/scan-cleanup/nativeWire.generated';
import {
    decodeScanCleanupWasmAnalyzeResult,
    decodeScanCleanupWasmPlanAnalysisResult,
    decodeScanCleanupWasmReduceInkPriorResult,
    decodeScanCleanupWasmSampleInkResult,
    encodeScanCleanupWasmReduceInkPriorRequest,
    encodeScanCleanupWasmRenderPageRequest,
    encodeScanCleanupWasmSampleInkRequest,
    InvalidScanCleanupWasmResultError,
    type TScanCleanupWasmDocumentInkPrior,
    type TScanCleanupWasmDocumentInkSample,
} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import {
    SCAN_CLEANUP_WASM_ATTACHMENT_HEADER_BYTES,
    SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_FOREGROUND_SELECTION,
    SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_MRC_BACKGROUND,
    SCAN_CLEANUP_WASM_OP_REDUCE_INK_PRIOR,
    SCAN_CLEANUP_WASM_OP_RENDER_PAGE,
    SCAN_CLEANUP_WASM_OP_SAMPLE_INK,
    SCAN_CLEANUP_WASM_PLANES_RAW,
    SCAN_CLEANUP_WASM_REQUEST_HEADER_BYTES,
    SCAN_CLEANUP_WASM_REQUEST_VERSION,
} from '@contracts/scan-cleanup/browserScanCleanupWasm.generated';
import {
    isScanCleanupInkSampleEligible,
    resolveScanCleanupInkCalibration,
    type IScanCleanupInkCalibrationTarget,
    type IScanCleanupInkPlanningPage,
} from '@contracts/scan-cleanup/scanCleanupInkCalibration';
import {describe, expect, it, vi} from 'vitest';
import {createScanCleanupInkFrameEngine} from '@tests/helpers/scanCleanupInkFrameEngine';

const rect = {
    xPx: 0,
    yPx: 0,
    widthPx: 100,
    heightPx: 200,
};
const appliedMargins = {
    leftPx: 0,
    topPx: 0,
    rightPx: 0,
    bottomPx: 0,
};
function pageMetadata() {
    return {
        version: SCAN_CLEANUP_NATIVE_PROTOCOL_VERSION,
        sourcePageIndex: 0,
        layoutClassification: 'single-uncut-page',
        layoutConfidence: 0.9,
        cutterXPx: null,
        rotationDegrees: 0,
        canvasScope: 'page',
        excluded: false,
        blankOutputsSkipped: 0,
        outputCount: 1,
        outputs: [
            {
                half: 'full',
                sourceRegion: rect,
                contentBox: null,
                cropRect: rect,
                appliedMargins,
                inputWidthPx: 100,
                inputHeightPx: 200,
            },
        ],
        tier1Verdict: 'single-uncut-page',
        reconciled: false,
        clusterAgreement: 0,
    };
}

function outputMetadata() {
    return {
        version: SCAN_CLEANUP_NATIVE_PROTOCOL_VERSION,
        sourcePageIndex: 0,
        half: 'full',
        layoutClassification: 'single-uncut-page',
        layoutConfidence: 0.9,
        cutterXPx: null,
        sourceRegion: rect,
        contentBox: null,
        cropRect: rect,
        appliedMargins,
        outputWidthPx: 100,
        outputHeightPx: 200,
        canvasWidthPx: 100,
        canvasHeightPx: 200,
        foldClipLeftPx: 2,
        foldClipRightPx: 3,
        inputWidthPx: 100,
        inputHeightPx: 200,
        skewApplied: false,
        placementOffsetXPx: 0,
        placementOffsetYPx: 0,
        forwardTransform: null,
        inverseTransform: null,
        dewarpModel: null,
        dewarpMapping: null,
        rotationDegrees: 0,
        canvasScope: 'page',
        resamplePasses: 0,
        warnings: [],
        warningEvents: [],
    };
}

function fullSplitDiagnostics(): INativeScanCleanupSplitDiagnosticsV3 {
    return {
        analysisDpi: 150,
        deskewAngleDegrees: 0,
        deskewConfidence: 1,
        cutterSlope: 0,
        leftDeskewAngleDegrees: 0,
        rightDeskewAngleDegrees: 0,
        leftDeskewConfidence: 1,
        rightDeskewConfidence: 1,
        whitespaceX: 1075,
        foldX: 1142,
        decisionX: 1198,
        whitespaceScore: 0.98,
        bilateralScore: 1,
        leftPageScore: 1,
        rightPageScore: 1,
        leftContentScore: 1,
        rightContentScore: 1,
        leftSurfaceScore: 1,
        rightSurfaceScore: 1,
        leftInkPixels: 31_717,
        rightInkPixels: 20_784,
        outerMarginScore: 1,
        leftOuterMarginScore: 1,
        rightOuterMarginScore: 1,
        gutterScore: 1,
        agreementScore: 1,
        foldScore: 0.086,
        gutterDarknessScore: 0,
        softGutterScore: 0,
        softGutterCoverage: 0,
        softGutterContinuity: 0,
        softGutterMeanDepression: 0,
        sparseGutterScore: 1,
        sparseGutterCoverage: 1,
        sparseGutterContinuity: 1,
        sparseGutterMeanDepression: 24.64,
        aspectRatio: 1.4,
        aspectSpreadScore: 1,
        aspectSingleScore: 0,
        independentSpreadCues: 3,
        offcutBoundaryScore: 0,
        offcutEmptyScore: 0,
        offcutPopulatedScore: 0,
        offcutWidthScore: 0,
        offcutNoTextRowsScore: 0,
        alternativeProduct: 0,
        evidenceProduct: 0.699,
        whitespaceGatePassed: true,
        centralPositionGatePassed: true,
        bilateralGatePassed: true,
        outerMarginGatePassed: true,
        gutterGatePassed: true,
        independentGutterGatePassed: true,
        aspectSupportGatePassed: true,
        evidenceAgreementGatePassed: true,
        outerMarginRecovery: false,
        outerMarginWeakEdge: null,
        sparseSpreadRecovered: true,
        abstained: false,
        foldBand: {
            status: 'unmeasured',
            reason: 'fold-evidence-unquantified',
            nominalHalfWidthPx: 6,
        },
    };
}

describe('scan-cleanup native artifact codecs', () => {
    it('decodes split diagnostics carrying every field the native binary emits, and rejects a payload missing one', () => {
        const diagnostics = fullSplitDiagnostics();
        const page = {
            ...pageMetadata(),
            splitDiagnostics: diagnostics,
        };
        const decoded = decodeNativeScanCleanupPageMetadata(page);
        expect(decoded).toBe(page);
        expect(decoded.splitDiagnostics).toEqual(diagnostics);

        const {offcutPopulatedScore: _omitted, ...missingField} = diagnostics;
        expect(() =>
            decodeNativeScanCleanupPageMetadata({
                ...pageMetadata(),
                splitDiagnostics: missingField,
            }),
        ).toThrow();
        expect(() =>
            decodeNativeScanCleanupPageMetadata({
                ...pageMetadata(),
                splitDiagnostics: {
                    ...diagnostics,
                    foldBand: {
                        status: 'unmeasured',
                        reason: 'unknown',
                        nominalHalfWidthPx: 6,
                    },
                },
            }),
        ).toThrow('splitDiagnostics.foldBand.reason');
        expect(() =>
            decodeNativeScanCleanupPageMetadata({
                ...pageMetadata(),
                splitDiagnostics: {
                    ...diagnostics,
                    foldBand: {
                        status: 'measured',
                        leftXPx: 1,
                        rightXPx: 2,
                        extra: true,
                    },
                },
            }),
        ).toThrow('splitDiagnostics.foldBand.extra is not supported');
        expect(() =>
            decodeNativeScanCleanupPageMetadata({
                ...pageMetadata(),
                splitDiagnostics: {
                    ...diagnostics,
                    foldBand: null,
                },
            }),
        ).toThrow('splitDiagnostics.foldBand must be an object');
    });

    it('detaches split diagnostics from the caller-owned payload', () => {
        const input = fullSplitDiagnostics();
        const decoded = v.parse(NATIVE_SCAN_CLEANUP_SPLIT_DIAGNOSTICS_SCHEMA, input, {abortEarly: true});

        expect(decoded).not.toBe(input);
        expect(decoded.foldBand).not.toBe(input.foldBand);
        if (input.foldBand.status !== 'unmeasured' || decoded.foldBand.status !== 'unmeasured') {
            throw new Error('expected an unmeasured fold band');
        }
        input.foldBand.nominalHalfWidthPx = 99;
        expect(decoded.foldBand.nominalHalfWidthPx).toBe(6);
    });

    it('decodes page and output artifacts while preserving additive fields', () => {
        const page = {
            ...pageMetadata(),
            futurePageDiagnostic: {producer: 'vNext'},
        };
        const output = {
            ...outputMetadata(),
            futureOutputDiagnostic: {producer: 'vNext'},
        };

        expect(decodeNativeScanCleanupPageMetadata(page)).toBe(page);
        expect(decodeNativeScanCleanupOutputMetadata(output)).toBe(output);
        expect(decodeNativeScanCleanupPreviewPageMetadataJson(JSON.stringify(page))).toMatchObject({
            futurePageDiagnostic: {producer: 'vNext'},
            tier1Verdict: 'single-uncut-page',
        });
        expect(decodeNativeScanCleanupPreviewOutputMetadataJson(JSON.stringify(output))).toMatchObject({
            futureOutputDiagnostic: {producer: 'vNext'},
        });
    });

    it('decodes layout basis, first-pass confidence, cohort conflict and keep-half, and reads their absence as unknown', () => {
        const page = {
            ...pageMetadata(),
            layoutDecisionBasis: 'abstention-fallback',
            firstPassConfidence: 0.000_336,
            cohortConflict: {
                expectedClassification: 'spread',
                supportCount: 51,
                consideredCount: 52,
                reason: 'no-safe-cutter',
            },
            suggestedKeepHalf: {side: 'left', cutterRatio: 0.55},
        };
        const decoded = decodeNativeScanCleanupPageMetadata(page);
        expect(decoded).toMatchObject({
            layoutDecisionBasis: 'abstention-fallback',
            firstPassConfidence: 0.000_336,
            suggestedKeepHalf: {side: 'left', cutterRatio: 0.55},
        });
        expect(decoded.cohortConflict).toEqual(page.cohortConflict);
        const legacy = decodeNativeScanCleanupPageMetadata(pageMetadata());
        expect(legacy.layoutDecisionBasis).toBeUndefined();
        expect(legacy.cohortConflict).toBeUndefined();
        for (const malformed of [
            {...page, layoutDecisionBasis: 'guess'},
            {...page, firstPassConfidence: 1.5},
            {...page, cohortConflict: {...page.cohortConflict, supportCount: 60}},
            {...page, cohortConflict: {...page.cohortConflict, reason: 'cohort-says-so'}},
            {...page, suggestedKeepHalf: 'full'},
            {...page, suggestedKeepHalf: 'left'},
            {...page, suggestedKeepHalf: {side: 'left', cutterRatio: 1.5}},
            {...page, suggestedKeepHalf: {side: 'left'}},
        ]) {
            expect(() => decodeNativeScanCleanupPageMetadata(malformed)).toThrow();
        }
    });

    it('decodes native ink consistency diagnostics and rejects malformed values', () => {
        const diagnostics = {
            priorSampleCount: 12,
            priorSurvivalMedian: 0.42,
            survivalBefore: 0.31,
            survivalAfter: 0.39,
            addedInkPixels: 240,
            applied: true,
        };
        const output = {
            ...outputMetadata(),
            inkConsistencyDiagnostics: diagnostics,
        };

        expect(decodeNativeScanCleanupOutputMetadata(output)).toBe(output);
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...output,
                inkConsistencyDiagnostics: {
                    ...diagnostics,
                    survivalAfter: 1.01,
                },
            }),
        ).toThrow('inkConsistencyDiagnostics.survivalAfter');
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...output,
                inkConsistencyDiagnostics: {
                    ...diagnostics,
                    addedInkPixels: 1.5,
                },
            }),
        ).toThrow('inkConsistencyDiagnostics.addedInkPixels');
    });

    it('rejects malformed JSON and unsupported artifact versions as native failures', () => {
        for (const decode of [
            () => decodeNativeScanCleanupPageMetadataJson('{'),
            () =>
                decodeNativeScanCleanupPageMetadata({
                    ...pageMetadata(),
                    version: 4,
                }),
            () =>
                decodeNativeScanCleanupOutputMetadataJson(
                    JSON.stringify({
                        ...outputMetadata(),
                        version: 4,
                    }),
                ),
        ]) {
            expect(decode).toThrow(InvalidScanCleanupNativeArtifactError);
            try {
                decode();
            } catch (error) {
                expect(error).toMatchObject({code: 'native-failure'});
            }
        }
    });

    it('rejects invalid discriminants, non-finite numbers, and oversized page collections', () => {
        expect(() =>
            decodeNativeScanCleanupPageMetadata({
                ...pageMetadata(),
                layoutClassification: 'future-layout',
            }),
        ).toThrow('unknown discriminant');
        expect(() =>
            decodeNativeScanCleanupPageMetadata({
                ...pageMetadata(),
                layoutConfidence: Number.NaN,
            }),
        ).toThrow('must be finite');
        expect(() =>
            decodeNativeScanCleanupPageMetadata({
                ...pageMetadata(),
                outputCount: 3,
                outputs: [pageMetadata().outputs[0], pageMetadata().outputs[0], pageMetadata().outputs[0]],
            }),
        ).toThrow('protocol limit');
    });

    it('bounds structured warning events and rejects an artifact written without them', () => {
        const fitted = {
            code: 'matched-canvas-content-fitted',
            unit: 'px',
            contentWidth: 60,
            contentHeight: 50,
            innerWidth: 95,
            innerHeight: 95,
            documentCanvasWidth: 100,
            documentCanvasHeight: 100,
        } satisfies TScanCleanupWarningEvent;
        const paperDownscaled = {
            code: 'matched-canvas-paper-downscaled',
            unit: 'px',
            scalePercentTenths: 500,
            documentCanvasWidth: 50,
            documentCanvasHeight: 100,
            paperWidth: 100,
            paperHeight: 200,
        } satisfies TScanCleanupWarningEvent;
        // One decodable payload per code the catalog declares. The catalog owns
        // how many that is, so a code added to the contract without a case here
        // fails on this matrix rather than reaching an artifact undecoded.
        const declared: readonly TScanCleanupWarningEvent[] = [
            fitted,
            {
                code: 'matched-canvas-content-fitted-pages',
                pages: [requirePageNumber(1), requirePageNumber(2), requirePageNumber(5)],
            },
            {code: 'matched-canvas-margins-reduced'},
            {code: 'matched-canvas-margins-unavailable'},
            paperDownscaled,
            {code: 'matched-canvas-optical-centering-fallback'},
            {
                code: 'matched-canvas-intrinsic-overflow',
                leftPx: 7,
                rightPx: 3,
            },
            {
                code: 'matched-canvas-spread-headroom-trimmed',
                topPx: 12,
            },
            {
                code: 'matched-canvas-fold-columns-discarded',
                leftColumns: 5,
                rightColumns: 9,
            },
            {code: 'matched-canvas-dropped'},
            {
                code: 'matched-canvas-geometry-unmeasured',
                detail: 'pdfinfo exited with 1',
            },
            {
                code: 'matched-canvas-pages-resampled',
                pages: [requirePageNumber(3), requirePageNumber(1), requirePageNumber(SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES)],
            },
            {
                code: 'matched-canvas-pages-scaled-in-place',
                pages: [requirePageNumber(1)],
            },
            {
                code: 'matched-canvas-document-dpi-normalized',
                canvasDpi: 299.6,
                finestPageDpi: 400.2,
            },
            {
                code: 'matched-canvas-page-dpi-capped',
                pageNumber: requirePageNumber(3),
                appliedDpiThousandths: 200_000,
                requestedDpiThousandths: 300_000,
            },
            {
                code: 'render-dpi-limited',
                appliedDpiThousandths: 288_500,
                requestedDpiThousandths: 400_000,
            },
        ];
        const withEvents = {
            ...outputMetadata(),
            warningEvents: [
                ...declared,
                // The optional rectangles are absent as a pair, and a page
                // list keeps the order its producer found the pages in.
                {
                    code: 'matched-canvas-content-fitted',
                    unit: 'pt',
                    contentWidth: 343.25,
                    contentHeight: 171.7,
                    innerWidth: 371.7,
                    innerHeight: 171.7,
                },
            ],
        };
        const atLimit = {
            ...outputMetadata(),
            warningEvents: Array.from({length: MAX_SCAN_CLEANUP_WARNING_EVENTS}, () => ({code: 'matched-canvas-margins-reduced'})),
        };

        expect(declared).toHaveLength(SCAN_CLEANUP_WARNING_EVENT_CODES.length);
        expect(new Set(declared.map((event) => event.code))).toEqual(new Set(SCAN_CLEANUP_WARNING_EVENT_CODES));
        expect(decodeNativeScanCleanupOutputMetadata(withEvents)).toBe(withEvents);
        // The ceiling is a bound the contract states, not a number this test
        // decides: one output may report exactly that many conditions.
        expect(decodeNativeScanCleanupOutputMetadata(atLimit)).toBe(atLimit);
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                warningEvents: undefined,
            }),
        ).toThrow(InvalidScanCleanupNativeArtifactError);

        // Each rejection names itself. A bare loop reports only the assertion
        // that failed, which for twenty-odd malformed payloads is not enough to
        // tell which payload the decoder let through.
        const rejected: ReadonlyArray<{
            label: string;
            warningEvents: unknown;
        }> = [
            {
                label: 'a code no catalog declares',
                warningEvents: [{code: 'engine-said-something'}],
            },
            {
                label: "a parameterless code carrying another code's parameters",
                warningEvents: [
                    {
                        ...fitted,
                        code: 'matched-canvas-margins-reduced',
                    },
                ],
            },
            {
                label: 'a non-finite extent',
                warningEvents: [
                    {
                        ...fitted,
                        contentWidth: Number.NaN,
                    },
                ],
            },
            {
                label: 'a fractional pixel extent',
                warningEvents: [
                    {
                        ...fitted,
                        contentWidth: 60.5,
                    },
                ],
            },
            {
                label: 'an overflow missing one side',
                warningEvents: [
                    {
                        code: 'matched-canvas-intrinsic-overflow',
                        leftPx: 1,
                    },
                ],
            },
            {
                label: 'a detail past the length limit',
                warningEvents: [
                    {
                        code: 'matched-canvas-geometry-unmeasured',
                        detail: 'x'.repeat(513),
                    },
                ],
            },
            {
                label: 'an empty page list',
                warningEvents: [
                    {
                        code: 'matched-canvas-pages-resampled',
                        pages: [],
                    },
                ],
            },
            // A rectangle is one measurement: half of it is a payload the
            // formatter would have to guess the other half of.
            {
                label: 'a document canvas rectangle missing its height',
                warningEvents: [
                    {
                        ...fitted,
                        documentCanvasHeight: undefined,
                    },
                ],
            },
            {
                label: 'a document canvas rectangle missing its width',
                warningEvents: [
                    {
                        ...fitted,
                        documentCanvasWidth: undefined,
                    },
                ],
            },
            {
                label: 'a paper rectangle missing its height',
                warningEvents: [
                    {
                        ...paperDownscaled,
                        paperHeight: undefined,
                    },
                ],
            },
            {
                label: 'a paper rectangle missing its width',
                warningEvents: [
                    {
                        ...paperDownscaled,
                        paperWidth: undefined,
                    },
                ],
            },
            // Every numeric parameter is bounded, not merely finite.
            {
                label: 'an extent past the bound',
                warningEvents: [
                    {
                        ...fitted,
                        contentWidth: 1_000_001,
                    },
                ],
            },
            {
                label: 'a scale past the bound',
                warningEvents: [
                    {
                        ...paperDownscaled,
                        scalePercentTenths: 10_001,
                    },
                ],
            },
            {
                label: 'a fractional scale in fixed-point tenths',
                warningEvents: [
                    {
                        ...paperDownscaled,
                        scalePercentTenths: 50.5,
                    },
                ],
            },
            {
                label: 'a count past the bound',
                warningEvents: [
                    {
                        code: 'matched-canvas-intrinsic-overflow',
                        leftPx: 1_000_001,
                        rightPx: 0,
                    },
                ],
            },
            {
                label: 'a normalized DPI past the bound',
                warningEvents: [
                    {
                        code: 'matched-canvas-document-dpi-normalized',
                        canvasDpi: 300,
                        finestPageDpi: 100_001,
                    },
                ],
            },
            {
                label: 'a limited render DPI past the bound',
                warningEvents: [
                    {
                        code: 'render-dpi-limited',
                        appliedDpiThousandths: 100_000_001,
                        requestedDpiThousandths: 400_000,
                    },
                ],
            },
            {
                label: 'a fractional limited render DPI in fixed-point thousandths',
                warningEvents: [
                    {
                        code: 'render-dpi-limited',
                        appliedDpiThousandths: 288_500.5,
                        requestedDpiThousandths: 400_000,
                    },
                ],
            },
            // The capped page reports the same fixed-point DPI the render limit
            // does, so a producer that rounded it in the formatter's language
            // instead of its own is rejected here rather than printed.
            {
                label: 'a fractional capped page DPI in fixed-point thousandths',
                warningEvents: [
                    {
                        code: 'matched-canvas-page-dpi-capped',
                        pageNumber: 3,
                        appliedDpiThousandths: 200_000.5,
                        requestedDpiThousandths: 300_000,
                    },
                ],
            },
            {
                label: 'a capped page DPI below one quantum',
                warningEvents: [
                    {
                        code: 'matched-canvas-page-dpi-capped',
                        pageNumber: 3,
                        appliedDpiThousandths: 0,
                        requestedDpiThousandths: 300_000,
                    },
                ],
            },
            {
                label: 'a capped page past the page limit',
                warningEvents: [
                    {
                        code: 'matched-canvas-page-dpi-capped',
                        pageNumber: Number.MAX_SAFE_INTEGER + 1,
                        appliedDpiThousandths: 200_000,
                        requestedDpiThousandths: 300_000,
                    },
                ],
            },
            {
                label: 'a page list naming a page past the page limit',
                warningEvents: [
                    {
                        code: 'matched-canvas-pages-resampled',
                        pages: [Number.MAX_SAFE_INTEGER + 1],
                    },
                ],
            },
            // A repeated page means the producer lost count of its own set;
            // the list is a set kept in the order the pages were found.
            {
                label: 'a page list repeating a page',
                warningEvents: [
                    {
                        code: 'matched-canvas-pages-resampled',
                        pages: [3, 1, 3],
                    },
                ],
            },
            {
                label: 'one condition past the protocol ceiling',
                warningEvents: Array.from({length: MAX_SCAN_CLEANUP_WARNING_EVENTS + 1}, () => ({code: 'matched-canvas-margins-reduced'})),
            },
            {
                label: 'a warning channel that is not an array',
                warningEvents: 'not-an-array',
            },
        ];

        expect(new Set(rejected.map(({label}) => label)).size).toBe(rejected.length);
        for (const {label, warningEvents} of rejected) {
            expect(
                () =>
                    decodeNativeScanCleanupOutputMetadata({
                        ...outputMetadata(),
                        warningEvents,
                    }),
                label,
            ).toThrow(InvalidScanCleanupNativeArtifactError);
        }
    });

    it('rejects malformed nested output geometry before a consumer can use it', () => {
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                forwardTransform: {matrix: [[1, 0, 0]]},
            }),
        ).toThrow('must be 3x3');
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                dewarpMapping: {
                    columns: 2,
                    rows: 2,
                    outputOrigin: {
                        x: 0,
                        y: 0,
                    },
                    outputWidth: 100,
                    outputHeight: 200,
                    outputToSource: [],
                    sourceToOutput: [],
                },
            }),
        ).toThrow('length does not match its grid');
    });

    it('decodes the source clip of a lossless placement and rejects an empty one', () => {
        const sourceClipRect = {
            x: 20,
            y: 0,
            width: 75,
            height: 100,
        };
        const placement = {
            cropRect: {
                x: 7.5,
                y: 0,
                width: 100,
                height: 100,
            },
            sourceClipRect,
            contentScaled: false,
        };
        const page = (pdfPlacement: typeof placement) => ({
            ...pageMetadata(),
            outputs: [
                {
                    ...pageMetadata().outputs[0],
                    pdfPlacement,
                },
            ],
        });
        const emptyClip = {
            ...placement,
            sourceClipRect: {
                ...sourceClipRect,
                width: 0,
            },
        };

        expect(decodeNativeScanCleanupPageMetadata(page(placement)).outputs?.[0]?.pdfPlacement?.sourceClipRect).toEqual(sourceClipRect);
        expect(
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                sourcePdfPlacement: placement,
            }).sourcePdfPlacement?.sourceClipRect,
        ).toEqual(sourceClipRect);
        expect(() => decodeNativeScanCleanupPageMetadata(page(emptyClip))).toThrow(InvalidScanCleanupNativeArtifactError);
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                sourcePdfPlacement: emptyClip,
            }),
        ).toThrow(InvalidScanCleanupNativeArtifactError);
    });

    it('validates persisted spread binarization decisions', () => {
        const output = {
            ...outputMetadata(),
            binarizationMode: 'otsu',
            binarizationDiagnostics: {
                route: 'otsu',
                robustContrast: 80,
                illuminationDeviation: 4,
                edgeDensity: 0.12,
                estimatedStrokeWidthPx: 3,
                darkBorderCoverage: 0,
                otsuAdaptiveAgreement: 0.98,
                spreadPlan: {
                    route: 'otsu',
                    thresholdAnchor: 127,
                    thresholdRadius: 27,
                    strokeWidthAnchorPx: 2.5,
                    xHeightAnchorPx: 18,
                    documentAnchor: true,
                    jointCandidateRoute: 'otsu',
                    leftCandidateRoute: 'wolf',
                    rightCandidateRoute: 'otsu',
                    decision: 'perLeafAnchorDrift',
                },
            },
        };

        expect(decodeNativeScanCleanupOutputMetadata(output)).toBe(output);
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...output,
                binarizationDiagnostics: {
                    ...output.binarizationDiagnostics,
                    spreadPlan: {
                        ...output.binarizationDiagnostics.spreadPlan,
                        thresholdAnchor: 256,
                    },
                },
            }),
        ).toThrow('thresholdAnchor must be <= 255');
    });

    it('accepts a recorded left white-tail overhang when the optical box stays bounded', () => {
        const output = {
            ...outputMetadata(),
            matchedCanvasContentWidthPx: 1000,
            matchedCanvasContentHeightPx: 500,
            intrinsicRasterWidthPx: 1000,
            intrinsicRasterHeightPx: 500,
            canvasWidthPx: 1000,
            canvasHeightPx: 500,
            matchedCanvasOpticalPlacement: true,
            matchedCanvasOpticalContentLeftPx: 300,
            matchedCanvasOpticalContentRightPx: 950,
            matchedCanvasIntrinsicOverflowLeftPx: 125,
            softMarginsPx: [200, 0, 200, 0],
            appliedMargins: {
                leftPx: 100,
                topPx: 0,
                rightPx: 100,
                bottomPx: 0,
            },
            placementOffsetXPx: 0,
            placementOffsetYPx: 0,
        };

        expect(decodeNativeScanCleanupOutputMetadata(output)).toBe(output);
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...output,
                matchedCanvasIntrinsicOverflowLeftPx: 1001,
            }),
        ).toThrow('intrinsic content placement exceeds its canvas');
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...output,
                appliedMargins: {
                    ...output.appliedMargins,
                    leftPx: 200,
                },
            }),
        ).toThrow('intrinsic content placement exceeds its canvas');
    });

    it('rejects inconsistent or fully off-canvas intrinsic overflow intervals', () => {
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                matchedCanvasContentWidthPx: 200,
                canvasWidthPx: 100,
                matchedCanvasIntrinsicOverflowLeftPx: 200,
                placementOffsetXPx: 0,
            }),
        ).toThrow('intrinsic content placement exceeds its canvas');
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                matchedCanvasIntrinsicOverflowLeftPx: 10,
                placementOffsetXPx: 5,
            }),
        ).toThrow('intrinsic content placement exceeds its canvas');
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                matchedCanvasIntrinsicOverflowTopPx: 201,
                placementOffsetYPx: 0,
            }),
        ).toThrow('intrinsic content placement exceeds its canvas');
    });

    it('accepts a bounded top headroom trim that still intersects the canvas', () => {
        const output = {
            ...outputMetadata(),
            matchedCanvasIntrinsicOverflowTopPx: 80,
            placementOffsetYPx: 0,
        };

        expect(decodeNativeScanCleanupOutputMetadata(output)).toBe(output);
    });

    it('rejects fold clipping that removes the complete placed source interval', () => {
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                foldClipLeftPx: 40,
                foldClipRightPx: 60,
            }),
        ).toThrow('intrinsic content placement exceeds its canvas');
    });

    it('accepts omitted and numeric fold clips but rejects explicit null values', () => {
        const omitted = outputMetadata();
        delete (omitted as Partial<typeof omitted>).foldClipLeftPx;
        delete (omitted as Partial<typeof omitted>).foldClipRightPx;

        const decodedOmitted = decodeNativeScanCleanupOutputMetadata(omitted);
        expect(decodedOmitted.foldClipLeftPx).toBeUndefined();
        expect(decodedOmitted.foldClipRightPx).toBeUndefined();
        expect(decodedOmitted.cropRect).toEqual(outputMetadata().cropRect);
        expect(decodeNativeScanCleanupOutputMetadata(outputMetadata())).toMatchObject({
            foldClipLeftPx: 2,
            foldClipRightPx: 3,
        });
        for (const key of ['foldClipLeftPx', 'foldClipRightPx'] as const) {
            expect(() =>
                decodeNativeScanCleanupOutputMetadata({
                    ...outputMetadata(),
                    [key]: null,
                }),
            ).toThrow(`${key} must be a safe integer >= 0`);
        }
    });

    it('enforces preview-only required metadata at the native preview boundary', () => {
        const page = pageMetadata();
        delete (page.outputs[0] as Partial<(typeof page.outputs)[number]>).appliedMargins;
        expect(() => decodeNativeScanCleanupPreviewPageMetadataJson(JSON.stringify(page))).toThrow(
            'appliedMargins is required for preview',
        );

        const output = outputMetadata();
        delete (output as Partial<typeof output>).sourceRegion;
        expect(() => decodeNativeScanCleanupPreviewOutputMetadataJson(JSON.stringify(output))).toThrow(
            'sourceRegion is required for preview',
        );
    });
});

function buildWasmResultFrame(pageJson: string, detailsJson: string): Uint8Array<ArrayBuffer> {
    const encoder = new TextEncoder();
    const page = encoder.encode(pageJson);
    const details = encoder.encode(detailsJson);
    const frame = new Uint8Array(12 + page.byteLength + details.byteLength);
    const view = new DataView(frame.buffer);
    view.setUint32(0, page.byteLength, true);
    view.setUint32(4, details.byteLength, true);
    view.setUint32(8, 0, true);
    frame.set(page, 12);
    frame.set(details, 12 + page.byteLength);
    return frame;
}

describe('scan-cleanup analysis details', () => {
    const primary = {index: 0, view: 'primary', rerun: false} satisfies AnalysisJob;
    const alternate = {index: 1, view: 'alternate', rerun: false} satisfies AnalysisJob;
    const pageJson = JSON.stringify(pageMetadata());

    it.each([
        ['missing fields', {}],
        ['unknown view', {...primary, view: 'other'}],
        ['negative index', {...primary, index: -1}],
        ['fractional index', {...primary, index: 0.5}],
        ['unsafe index', {...primary, index: Number.MAX_SAFE_INTEGER + 1}],
        ['non-boolean rerun', {...primary, rerun: 0}],
        ['non-object prior', {...primary, documentPrior: []}],
        ['unknown field', {...primary, extra: true}],
    ])('rejects an analysis job with %s', (_label, job) => {
        const details = JSON.stringify({kind: 'analyze', jobs: [job]});
        expect(() => decodeScanCleanupPlanAnalysisDetails(details)).toThrow(InvalidScanCleanupNativeArtifactError);
        expect(() => decodeScanCleanupWasmPlanAnalysisResult(buildWasmResultFrame('', details))).toThrow(InvalidScanCleanupWasmResultError);
    });

    it('admits valid jobs for the declared inputs and preserves the opaque prior', () => {
        const documentPrior = {
            dominantLayout: 'two-page-spread',
            clusterDims: {widthPx: 100, heightPx: 200},
            agreementStrength: 0.8,
        } satisfies NonNullable<AnalysisJob['documentPrior']>;
        const rerun = {...primary, rerun: true, documentPrior};
        const details = JSON.stringify({kind: 'analyze', jobs: [{...primary, documentPrior: null}, alternate, rerun]});
        const decoded = decodeScanCleanupWasmPlanAnalysisResult(buildWasmResultFrame('', details));
        expect(decoded).toEqual({kind: 'analyze', jobs: [primary, alternate, rerun]});
        if (decoded.kind !== 'analyze') {
            throw new Error('expected analysis jobs');
        }
        const admission = {pageCount: 2, hasAlternateForIndex: (index: number) => index === 1};
        expect(() => validateScanCleanupAnalysisJobs(decoded.jobs, admission)).not.toThrow();
        expect(() => validateScanCleanupAnalysisJobs([{...primary, index: 2}], admission)).toThrow('out-of-range page index 2');
        expect(() => validateScanCleanupAnalysisJobs([{...alternate, index: 0}], admission)).toThrow('has no alternate view');
    });

    it('passes reconciliation objects through and rejects missing, null, or array candidates', () => {
        const reconciliation = {opaque: {values: [1, 2]}};
        const decode = (value: unknown) =>
            decodeScanCleanupWasmAnalyzeResult(buildWasmResultFrame(pageJson, JSON.stringify({reconciliation: value})));
        expect(decode(reconciliation).reconciliation).toEqual(reconciliation);
        for (const value of [undefined, null, []]) {
            expect(() => decode(value)).toThrow(InvalidScanCleanupWasmResultError);
        }
    });

    it('requires every finished page to decode before handing results to the caller', () => {
        const valid = JSON.stringify({kind: 'finished', pages: [pageJson, pageJson]});
        expect(decodeScanCleanupPlanAnalysisDetails(valid)).toEqual({
            kind: 'finished',
            pages: Array.from({length: 2}, () => ({pageMetadataJson: pageJson, pageMetadata: pageMetadata()})),
        });
        const invalid = JSON.stringify({kind: 'finished', pages: [pageJson, '{}']});
        expect(() => decodeScanCleanupPlanAnalysisDetails(invalid)).toThrow(InvalidScanCleanupNativeArtifactError);
        expect(() => decodeScanCleanupWasmPlanAnalysisResult(buildWasmResultFrame('', invalid))).toThrow(InvalidScanCleanupWasmResultError);
    });
});

function readWasmRequestHeader(frame: Uint8Array) {
    const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
    const magic = new TextDecoder().decode(frame.subarray(0, 4));
    const version = view.getUint32(4, true);
    const operation = view.getUint32(8, true);
    const planes = view.getUint32(12, true);
    const jsonLen = view.getUint32(16, true);
    const attachmentCount = view.getUint32(20, true);
    const attachments: Array<{role: number; length: number}> = [];
    let offset = SCAN_CLEANUP_WASM_REQUEST_HEADER_BYTES;
    for (let index = 0; index < attachmentCount; index += 1) {
        attachments.push({
            role: view.getUint32(offset, true),
            length: view.getUint32(offset + 4, true),
        });
        offset += SCAN_CLEANUP_WASM_ATTACHMENT_HEADER_BYTES;
    }
    const json = JSON.parse(new TextDecoder().decode(frame.subarray(offset, offset + jsonLen))) as Record<string, unknown>;
    return {
        magic,
        version,
        operation,
        planes,
        attachments,
        json,
    };
}

describe('scan-cleanup WASM ink calibration codec and host-neutral orchestration', () => {
    const sampleA: TScanCleanupWasmDocumentInkSample = {
        metrics: {
            inkFraction: 0.16,
            erosionSurvival: 0.45,
        },
        width: 120,
        height: 100,
    };
    const calibratedPrior: TScanCleanupWasmDocumentInkPrior = {
        status: 'calibrated',
        sampleCount: 12,
        survivalP10: 0.525,
        survivalMedian: 0.525,
        survivalP90: 0.525,
        referenceWidth: 120,
        referenceHeight: 100,
    };

    it('encodes and decodes op 4 (sample ink) and op 5 (reduce ink prior) frames', () => {
        const selection = new Uint8Array([1, 2, 3, 4]);
        const background = new Uint8Array([5, 6, 7]);
        const sampleFrame = encodeScanCleanupWasmSampleInkRequest({
            page: {
                sourcePageIndex: 2,
                outputMode: 'bw',
                sourceHasBilevelLayer: true,
                thickness: 0,
                maxPixels: 160_000_000,
                maxDimensionPx: 40_000,
            },
            trustedMrc: {
                selection,
                selectionEncoding: 'jbig2',
                background,
            },
        });
        const sampleHeader = readWasmRequestHeader(sampleFrame);
        expect(sampleHeader).toMatchObject({
            magic: 'ESCW',
            version: SCAN_CLEANUP_WASM_REQUEST_VERSION,
            operation: SCAN_CLEANUP_WASM_OP_SAMPLE_INK,
            planes: SCAN_CLEANUP_WASM_PLANES_RAW,
            attachments: [
                {
                    role: SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_FOREGROUND_SELECTION,
                    length: 4,
                },
                {
                    role: SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_MRC_BACKGROUND,
                    length: 3,
                },
            ],
            json: {
                sourcePageIndex: 2,
                outputMode: 'bw',
                sourceHasBilevelLayer: true,
                thickness: 0,
                maxPixels: 160_000_000,
                maxDimensionPx: 40_000,
                trustedForegroundJbig2: true,
            },
        });

        expect(decodeScanCleanupWasmSampleInkResult(buildWasmResultFrame('', JSON.stringify({sample: sampleA})))).toEqual({
            sample: sampleA,
        });
        expect(decodeScanCleanupWasmSampleInkResult(buildWasmResultFrame('', JSON.stringify({sample: null})))).toEqual({
            sample: null,
        });
        expect(() =>
            decodeScanCleanupWasmSampleInkResult(
                buildWasmResultFrame(
                    '',
                    JSON.stringify({
                        sample: {
                            ...sampleA,
                            width: 0,
                        },
                    }),
                ),
            ),
        ).toThrow(InvalidScanCleanupWasmResultError);
        expect(() =>
            decodeScanCleanupWasmSampleInkResult(buildWasmResultFrame('{"unexpected":1}', JSON.stringify({sample: null}))),
        ).toThrow(InvalidScanCleanupWasmResultError);

        const reduceFrame = encodeScanCleanupWasmReduceInkPriorRequest({samples: [sampleA, null]});
        expect(readWasmRequestHeader(reduceFrame)).toMatchObject({
            version: SCAN_CLEANUP_WASM_REQUEST_VERSION,
            operation: SCAN_CLEANUP_WASM_OP_REDUCE_INK_PRIOR,
            planes: SCAN_CLEANUP_WASM_PLANES_RAW,
            attachments: [],
            json: {samples: [sampleA, null]},
        });
        expect(
            decodeScanCleanupWasmReduceInkPriorResult(buildWasmResultFrame('', JSON.stringify({documentInkPrior: calibratedPrior}))),
        ).toEqual({documentInkPrior: calibratedPrior});
        expect(
            decodeScanCleanupWasmReduceInkPriorResult(buildWasmResultFrame('', JSON.stringify({documentInkPrior: {status: 'none'}}))),
        ).toEqual({documentInkPrior: {status: 'none'}});
        expect(() =>
            decodeScanCleanupWasmReduceInkPriorResult(
                buildWasmResultFrame(
                    '',
                    JSON.stringify({
                        documentInkPrior: {
                            ...calibratedPrior,
                            sampleCount: 4,
                        },
                    }),
                ),
            ),
        ).toThrow(InvalidScanCleanupWasmResultError);
    });

    it('passes inkConsistency through op 1 render requests only when supplied', () => {
        const baseOptions = {
            dpi: 150,
            binarization: 'auto' as const,
            thickness: 0,
            normalizeIllumination: false,
            despeckle: false,
            outputMode: 'bw' as const,
            ocrMode: false,
            layout: 'force-single' as const,
            manualContentBoxes: {},
            cropContent: false,
            matchPageSize: false,
            pageAlignment: 'top-center' as const,
            placementOverrides: {},
            experimental: {autoDewarp: false},
            rotationDegrees: 0 as const,
            excluded: false,
            skipBlankPages: false,
            maxPixels: 160_000_000,
            maxDimensionPx: 40_000,
        };
        const withoutInk = encodeScanCleanupWasmRenderPageRequest({
            input: new Uint8Array([1, 2]),
            page: {
                options: baseOptions,
                sourcePageIndex: 0,
                canvasScope: 'document',
                renderMode: 'final',
            },
            planes: 'encoded',
        });
        const withoutInkHeader = readWasmRequestHeader(withoutInk);
        expect(withoutInkHeader.operation).toBe(SCAN_CLEANUP_WASM_OP_RENDER_PAGE);
        expect('inkConsistency' in withoutInkHeader.json).toBe(false);

        const withInk = encodeScanCleanupWasmRenderPageRequest({
            input: new Uint8Array([1, 2]),
            page: {
                options: baseOptions,
                sourcePageIndex: 0,
                canvasScope: 'document',
                renderMode: 'final',
                inkConsistency: {
                    documentInkPrior: calibratedPrior,
                    sourceSample: sampleA,
                },
            },
            planes: 'encoded',
        });
        expect(readWasmRequestHeader(withInk).json.inkConsistency).toEqual({
            documentInkPrior: calibratedPrior,
            sourceSample: sampleA,
        });
    });

    it('mirrors all three batch_cli ink calibration branches and preserves none vs absent', async () => {
        expect(
            isScanCleanupInkSampleEligible({
                outputMode: 'bw',
                sourceHasBilevelLayer: true,
                thickness: 0,
            }),
        ).toBe(true);
        expect(
            isScanCleanupInkSampleEligible({
                outputMode: 'grayscale',
                sourceHasBilevelLayer: true,
                thickness: 0,
            }),
        ).toBe(false);

        const dummyMrc = {
            selection: new Uint8Array([1]),
            selectionEncoding: 'raster' as const,
            background: new Uint8Array([2]),
        };

        // Branch (a) with status='none': zero engine calls, zero loads, returns status='none'.
        const loadSkipped = vi.fn(() => dummyMrc);
        const engineSkipped = vi.fn(() => buildWasmResultFrame('', JSON.stringify({sample: sampleA})));
        const branchANone = await resolveScanCleanupInkCalibration({
            pages: [
                {
                    sourcePageIndex: 0,
                    outputMode: 'bw',
                    sourceHasBilevelLayer: true,
                    thickness: 0,
                    maxPixels: 1_000_000,
                    maxDimensionPx: 4_000,
                    trustedMrc: {
                        selectionKey: 'sel-0',
                        backgroundKey: 'bg-0',
                        loadTrustedMrc: loadSkipped,
                    },
                },
            ],
            documentInkPrior: {status: 'none'},
            engine: createScanCleanupInkFrameEngine(engineSkipped),
        });
        expect(loadSkipped).not.toHaveBeenCalled();
        expect(engineSkipped).not.toHaveBeenCalled();
        expect(branchANone).toEqual({
            pageInkConsistencies: [undefined],
            resolvedDocumentInkPrior: {status: 'none'},
        });

        // Branch (a) with calibrated prior: samples only eligible planning pages.
        const loadIneligible = vi.fn(() => dummyMrc);
        const loadEligible = vi.fn(() => dummyMrc);
        const branchACalibrated = await resolveScanCleanupInkCalibration({
            pages: [
                {
                    sourcePageIndex: 0,
                    outputMode: 'bw',
                    sourceHasBilevelLayer: true,
                    thickness: 0,
                    maxPixels: 1_000_000,
                    maxDimensionPx: 4_000,
                    trustedMrc: {
                        selectionKey: 'sel-0',
                        backgroundKey: 'bg-0',
                        loadTrustedMrc: loadEligible,
                    },
                },
                {
                    sourcePageIndex: 1,
                    outputMode: 'grayscale',
                    sourceHasBilevelLayer: true,
                    thickness: 0,
                    maxPixels: 1_000_000,
                    maxDimensionPx: 4_000,
                    trustedMrc: {
                        selectionKey: 'sel-1',
                        backgroundKey: 'bg-1',
                        loadTrustedMrc: loadIneligible,
                    },
                },
            ],
            documentInkPrior: calibratedPrior,
            engine: createScanCleanupInkFrameEngine((frame) => {
                const header = readWasmRequestHeader(frame);
                expect(header.operation).toBe(SCAN_CLEANUP_WASM_OP_SAMPLE_INK);
                return buildWasmResultFrame('', JSON.stringify({sample: sampleA}));
            }),
        });
        expect(loadEligible).toHaveBeenCalledTimes(1);
        expect(loadIneligible).not.toHaveBeenCalled();
        expect(branchACalibrated).toEqual({
            pageInkConsistencies: [
                {
                    documentInkPrior: calibratedPrior,
                    sourceSample: sampleA,
                },
                undefined,
            ],
            resolvedDocumentInkPrior: calibratedPrior,
        });

        // Branch (b): calibration list reuses cached samples (including cached null) and samples cache misses.
        const planningCachedHitLoad = vi.fn(() => dummyMrc);
        const planningCachedNullLoad = vi.fn(() => dummyMrc);
        const planningCacheMissLoad = vi.fn(() => dummyMrc);
        const sampledPages: number[] = [];
        const calTargets: IScanCleanupInkCalibrationTarget[] = [
            {
                sourcePageIndex: 0,
                selectionKey: 'sel-0',
                backgroundKey: 'bg-0',
                maxPixels: 1_000_000,
                maxDimensionPx: 4_000,
                loadTrustedMrc: () => dummyMrc,
            },
            {
                sourcePageIndex: 1,
                selectionKey: 'sel-1',
                backgroundKey: 'bg-1',
                maxPixels: 1_000_000,
                maxDimensionPx: 4_000,
                loadTrustedMrc: () => dummyMrc,
            },
        ];
        const branchBPages: IScanCleanupInkPlanningPage[] = [
            {
                sourcePageIndex: 0,
                outputMode: 'bw',
                sourceHasBilevelLayer: true,
                thickness: 0,
                maxPixels: 1_000_000,
                maxDimensionPx: 4_000,
                trustedMrc: {
                    selectionKey: 'sel-0',
                    backgroundKey: 'bg-0',
                    loadTrustedMrc: planningCachedHitLoad,
                },
            },
            {
                sourcePageIndex: 1,
                outputMode: 'bw',
                sourceHasBilevelLayer: true,
                thickness: 0,
                maxPixels: 1_000_000,
                maxDimensionPx: 4_000,
                trustedMrc: {
                    selectionKey: 'sel-1',
                    backgroundKey: 'bg-1',
                    loadTrustedMrc: planningCachedNullLoad,
                },
            },
            {
                sourcePageIndex: 2,
                outputMode: 'bw',
                sourceHasBilevelLayer: true,
                thickness: 0,
                maxPixels: 1_000_000,
                maxDimensionPx: 4_000,
                trustedMrc: {
                    selectionKey: 'sel-2',
                    backgroundKey: 'bg-2',
                    loadTrustedMrc: planningCacheMissLoad,
                },
            },
        ];
        const branchB = await resolveScanCleanupInkCalibration({
            pages: branchBPages,
            inkCalibrationPages: calTargets,
            engine: createScanCleanupInkFrameEngine((frame) => {
                const header = readWasmRequestHeader(frame);
                if (header.operation === SCAN_CLEANUP_WASM_OP_SAMPLE_INK) {
                    const pageIndex = Number(header.json.sourcePageIndex);
                    sampledPages.push(pageIndex);
                    return buildWasmResultFrame('', JSON.stringify({sample: pageIndex === 1 ? null : sampleA}));
                }
                expect(header.operation).toBe(SCAN_CLEANUP_WASM_OP_REDUCE_INK_PRIOR);
                return buildWasmResultFrame('', JSON.stringify({documentInkPrior: calibratedPrior}));
            }),
        });
        expect(planningCachedHitLoad).not.toHaveBeenCalled();
        expect(planningCachedNullLoad).not.toHaveBeenCalled();
        expect(planningCacheMissLoad).toHaveBeenCalledTimes(1);
        expect(sampledPages).toEqual([0, 1, 2]);
        expect(branchB).toEqual({
            pageInkConsistencies: [
                {
                    documentInkPrior: calibratedPrior,
                    sourceSample: sampleA,
                },
                undefined,
                {
                    documentInkPrior: calibratedPrior,
                    sourceSample: sampleA,
                },
            ],
            resolvedDocumentInkPrior: calibratedPrior,
        });

        // Branch (c): neither prior nor calibration list -> resolvedDocumentInkPrior is absent (undefined).
        const branchC = await resolveScanCleanupInkCalibration({
            pages: [branchBPages[0]!],
            engine: createScanCleanupInkFrameEngine((frame) => {
                const header = readWasmRequestHeader(frame);
                if (header.operation === SCAN_CLEANUP_WASM_OP_SAMPLE_INK) {
                    return buildWasmResultFrame('', JSON.stringify({sample: sampleA}));
                }
                return buildWasmResultFrame('', JSON.stringify({documentInkPrior: calibratedPrior}));
            }),
        });
        expect('resolvedDocumentInkPrior' in branchC).toBe(false);
        expect(branchC.resolvedDocumentInkPrior).toBeUndefined();
        expect(branchC.pageInkConsistencies).toEqual([
            {
                documentInkPrior: calibratedPrior,
                sourceSample: sampleA,
            },
        ]);
    });

    it('stops dispatching, drains active workers, and avoids entering runEngine after a concurrent calibration read failure', async () => {
        const secondRead = Promise.withResolvers<{selection: Uint8Array; selectionEncoding: 'raster'; background: Uint8Array}>();
        let secondSettled = false;
        let thirdStarted = false;
        let engineCalls = 0;

        const targets: IScanCleanupInkCalibrationTarget[] = [
            {
                sourcePageIndex: 0,
                maxPixels: 1_000_000,
                maxDimensionPx: 4_000,
                selectionKey: 'sel-0',
                backgroundKey: 'bg-0',
                loadTrustedMrc: async () => {
                    throw new Error('EIO: simulated mask read failure');
                },
            },
            {
                sourcePageIndex: 1,
                maxPixels: 1_000_000,
                maxDimensionPx: 4_000,
                selectionKey: 'sel-1',
                backgroundKey: 'bg-1',
                loadTrustedMrc: async () => {
                    try {
                        return await secondRead.promise;
                    } finally {
                        secondSettled = true;
                    }
                },
            },
            {
                sourcePageIndex: 2,
                maxPixels: 1_000_000,
                maxDimensionPx: 4_000,
                selectionKey: 'sel-2',
                backgroundKey: 'bg-2',
                loadTrustedMrc: async () => {
                    thirdStarted = true;
                    return {selection: new Uint8Array([1]), selectionEncoding: 'raster' as const, background: new Uint8Array([2])};
                },
            },
        ];

        let settled = false;
        const pending = resolveScanCleanupInkCalibration({
            pages: [],
            inkCalibrationPages: targets,
            concurrency: 2,
            engine: createScanCleanupInkFrameEngine(() => {
                engineCalls += 1;
                return buildWasmResultFrame('', JSON.stringify({sample: null}));
            }),
        }).then(
            () => {
                settled = true;
                return null;
            },
            (error: unknown) => {
                settled = true;
                return error;
            },
        );

        await Promise.resolve();
        await Promise.resolve();
        expect(settled).toBe(false);
        expect(secondSettled).toBe(false);

        secondRead.resolve({selection: new Uint8Array([1]), selectionEncoding: 'raster', background: new Uint8Array([2])});
        const error = await pending;
        expect(error).toBeInstanceOf(Error);
        expect((error as Error).message).toContain('EIO: simulated mask read failure');
        expect(secondSettled).toBe(true);
        expect(engineCalls).toBe(0);
        expect(thirdStarted).toBe(false);
    });
});
