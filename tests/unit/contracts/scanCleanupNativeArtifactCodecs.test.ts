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
import { SCAN_CLEANUP_NATIVE_PROTOCOL_VERSION } from '@contracts/scan-cleanup/nativeProtocolV3';
import type { INativeScanCleanupSplitDiagnosticsV3 } from '@contracts/scan-cleanup/nativeProtocolV3';
import type { AnalysisJob } from '@contracts/scan-cleanup/nativeWire.generated';
import {
    decodeScanCleanupRenderPageOrientationDetails,
    decodeScanCleanupWasmAnalyzeResult,
    decodeScanCleanupWasmPlanAnalysisResult,
    decodeScanCleanupWasmRenderPageResult,
    decodeScanCleanupWasmRenderPreviewResult,
    encodeScanCleanupWasmAnalyzeRequest,
    encodeScanCleanupWasmRenderPageRequest,
    encodeScanCleanupWasmRenderPreviewRequest,
    InvalidScanCleanupWasmResultError,
    measureScanCleanupWasmRequestFrameBytes,
    prepareScanCleanupWasmAnalyzeRequest,
    prepareScanCleanupWasmRenderPageRequest,
    prepareScanCleanupWasmRenderPreviewRequest,
    writeScanCleanupWasmRequestFrameInto,
} from '@contracts/scan-cleanup/browserScanCleanupWasm';
import {
    SCAN_CLEANUP_WASM_PLANE_ENCODING_RAW,
    SCAN_CLEANUP_WASM_PLANE_KIND_GRAY8,
    SCAN_CLEANUP_WASM_PLANE_ROLE_COMPOSITE,
} from '@contracts/scan-cleanup/browserScanCleanupWasm.generated';
import { describe, expect, it } from 'vitest';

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

        const { offcutPopulatedScore: _omitted, ...missingField } = diagnostics;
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

    it('decodes page and output artifacts while preserving additive fields', () => {
        const page = {
            ...pageMetadata(),
            futurePageDiagnostic: { producer: 'vNext' },
        };
        const output = {
            ...outputMetadata(),
            futureOutputDiagnostic: { producer: 'vNext' },
        };

        expect(decodeNativeScanCleanupPageMetadata(page)).toBe(page);
        expect(decodeNativeScanCleanupOutputMetadata(output)).toBe(output);
        expect(decodeNativeScanCleanupPreviewPageMetadataJson(JSON.stringify(page))).toMatchObject({
            futurePageDiagnostic: { producer: 'vNext' },
            tier1Verdict: 'single-uncut-page',
        });
        expect(decodeNativeScanCleanupPreviewOutputMetadataJson(JSON.stringify(output))).toMatchObject({
            futureOutputDiagnostic: { producer: 'vNext' },
        });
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
                expect(error).toMatchObject({ code: 'native-failure' });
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

    it('rejects malformed nested output geometry before a consumer can use it', () => {
        expect(() =>
            decodeNativeScanCleanupOutputMetadata({
                ...outputMetadata(),
                forwardTransform: { matrix: [[1, 0, 0]] },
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
    const primary = { index: 0, view: 'primary', rerun: false } satisfies AnalysisJob;
    const alternate = { index: 1, view: 'alternate', rerun: false } satisfies AnalysisJob;
    const pageJson = JSON.stringify(pageMetadata());

    it.each([
        ['missing fields', {}],
        ['unknown view', { ...primary, view: 'other' }],
        ['negative index', { ...primary, index: -1 }],
        ['fractional index', { ...primary, index: 0.5 }],
        ['unsafe index', { ...primary, index: Number.MAX_SAFE_INTEGER + 1 }],
        ['non-boolean rerun', { ...primary, rerun: 0 }],
        ['non-object prior', { ...primary, documentPrior: [] }],
        ['unknown field', { ...primary, extra: true }],
    ])('rejects an analysis job with %s', (_label, job) => {
        const details = JSON.stringify({ kind: 'analyze', jobs: [job] });
        expect(() => decodeScanCleanupPlanAnalysisDetails(details)).toThrow(InvalidScanCleanupNativeArtifactError);
        expect(() => decodeScanCleanupWasmPlanAnalysisResult(buildWasmResultFrame('', details))).toThrow(InvalidScanCleanupWasmResultError);
    });

    it('admits valid jobs for the declared inputs and preserves the opaque prior', () => {
        const documentPrior = {
            dominantLayout: 'two-page-spread',
            clusterDims: { widthPx: 100, heightPx: 200 },
            agreementStrength: 0.8,
        } satisfies NonNullable<AnalysisJob['documentPrior']>;
        const rerun = { ...primary, rerun: true, documentPrior };
        const details = JSON.stringify({ kind: 'analyze', jobs: [{ ...primary, documentPrior: null }, alternate, rerun] });
        const decoded = decodeScanCleanupWasmPlanAnalysisResult(buildWasmResultFrame('', details));
        expect(decoded).toEqual({ kind: 'analyze', jobs: [primary, alternate, rerun] });
        if (decoded.kind !== 'analyze') {
            throw new Error('expected analysis jobs');
        }
        const admission = { pageCount: 2, hasAlternateForIndex: (index: number) => index === 1 };
        expect(() => validateScanCleanupAnalysisJobs(decoded.jobs, admission)).not.toThrow();
        expect(() => validateScanCleanupAnalysisJobs([{ ...primary, index: 2 }], admission)).toThrow('out-of-range page index 2');
        expect(() => validateScanCleanupAnalysisJobs([{ ...alternate, index: 0 }], admission)).toThrow('has no alternate view');
    });

    it('passes reconciliation objects through and rejects missing, null, or array candidates', () => {
        const reconciliation = { opaque: { values: [1, 2] } };
        const decode = (value: unknown) =>
            decodeScanCleanupWasmAnalyzeResult(buildWasmResultFrame(pageJson, JSON.stringify({ reconciliation: value })));
        expect(decode(reconciliation).reconciliation).toEqual(reconciliation);
        for (const value of [undefined, null, []]) {
            expect(() => decode(value)).toThrow(InvalidScanCleanupWasmResultError);
        }
    });

    it('requires every finished page to decode before handing results to the caller', () => {
        const valid = JSON.stringify({ kind: 'finished', pages: [pageJson, pageJson] });
        expect(decodeScanCleanupPlanAnalysisDetails(valid)).toEqual({
            kind: 'finished',
            pages: Array.from({ length: 2 }, () => ({ pageMetadataJson: pageJson, pageMetadata: pageMetadata() })),
        });
        const invalid = JSON.stringify({ kind: 'finished', pages: [pageJson, '{}'] });
        expect(() => decodeScanCleanupPlanAnalysisDetails(invalid)).toThrow(InvalidScanCleanupNativeArtifactError);
        expect(() => decodeScanCleanupWasmPlanAnalysisResult(buildWasmResultFrame('', invalid))).toThrow(InvalidScanCleanupWasmResultError);
    });
});

describe('scan-cleanup WASM request frame writer', () => {
    it('writes byte-identical frames directly into a non-zero-offset target slice across request types', () => {
        const inputBytes = Uint8Array.of(0x50, 0x36, 0x0a, 1, 2, 3, 4, 5);
        const analysisBytes = Uint8Array.of(9, 8, 7, 6);
        const selectionBytes = Uint8Array.of(0xaa, 0xbb);
        const backgroundBytes = Uint8Array.of(0xcc, 0xdd, 0xee);
        const baseSourceBytes = Uint8Array.of(10, 20, 30);
        const baseCleanedBytes = Uint8Array.of(40, 50, 60, 70);
        const minimalOptions = { outputMode: 'auto', dpi: 150 } as never;

        const cases = [
            {
                encoded: encodeScanCleanupWasmRenderPreviewRequest({
                    input: inputBytes,
                    page: { options: minimalOptions, sourcePageIndex: 2, canvasScope: 'page' },
                    analysisPlane: { source: 'raster', raster: analysisBytes, dpi: 150 },
                    trustedMrc: { selection: selectionBytes, selectionEncoding: 'jbig2', background: backgroundBytes },
                    detail: {
                        geometry: {
                            outputHalf: 'full',
                            sourceOffsetXPx: 0,
                            sourceOffsetYPx: 0,
                            sourceWidthPx: 100,
                            sourceHeightPx: 100,
                            baseDpi: 150,
                            detailDpi: 300,
                        } as never,
                        baseMetadataJson: '{"half":"full"}',
                        baseSource: baseSourceBytes,
                        baseCleaned: baseCleanedBytes,
                    },
                    planeEncoding: 'png',
                }),
                prepared: prepareScanCleanupWasmRenderPreviewRequest({
                    input: inputBytes,
                    page: { options: minimalOptions, sourcePageIndex: 2, canvasScope: 'page' },
                    analysisPlane: { source: 'raster', raster: analysisBytes, dpi: 150 },
                    trustedMrc: { selection: selectionBytes, selectionEncoding: 'jbig2', background: backgroundBytes },
                    detail: {
                        geometry: {
                            outputHalf: 'full',
                            sourceOffsetXPx: 0,
                            sourceOffsetYPx: 0,
                            sourceWidthPx: 100,
                            sourceHeightPx: 100,
                            baseDpi: 150,
                            detailDpi: 300,
                        } as never,
                        baseMetadataJson: '{"half":"full"}',
                        baseSource: baseSourceBytes,
                        baseCleaned: baseCleanedBytes,
                    },
                    planeEncoding: 'png',
                }),
            },
            {
                encoded: encodeScanCleanupWasmRenderPageRequest({
                    input: inputBytes,
                    page: { options: minimalOptions, sourcePageIndex: 0, canvasScope: 'page', renderMode: 'final' },
                    analysisPlane: { source: 'input', dpi: 300 },
                    planes: 'encoded',
                }),
                prepared: prepareScanCleanupWasmRenderPageRequest({
                    input: inputBytes,
                    page: { options: minimalOptions, sourcePageIndex: 0, canvasScope: 'page', renderMode: 'final' },
                    analysisPlane: { source: 'input', dpi: 300 },
                    planes: 'encoded',
                }),
            },
            {
                encoded: encodeScanCleanupWasmAnalyzeRequest({
                    input: inputBytes,
                    page: { options: minimalOptions, sourcePageIndex: 1, canvasScope: 'page' } as never,
                }),
                prepared: prepareScanCleanupWasmAnalyzeRequest({
                    input: inputBytes,
                    page: { options: minimalOptions, sourcePageIndex: 1, canvasScope: 'page' } as never,
                }),
            },
        ];

        for (const { encoded, prepared } of cases) {
            const expectedBytes = measureScanCleanupWasmRequestFrameBytes(prepared);
            expect(expectedBytes).toBe(encoded.byteLength);

            const backing = new Uint8Array(expectedBytes + 32);
            backing.fill(0x5a);
            const slice = backing.subarray(13, 13 + expectedBytes);
            writeScanCleanupWasmRequestFrameInto(prepared, slice);

            expect(slice).toEqual(encoded);
            expect(backing.subarray(0, 13)).toEqual(new Uint8Array(13).fill(0x5a));
            expect(backing.subarray(13 + expectedBytes)).toEqual(new Uint8Array(19).fill(0x5a));
            expect(() => writeScanCleanupWasmRequestFrameInto(prepared, new Uint8Array(expectedBytes - 1))).toThrow(RangeError);
            expect(() => writeScanCleanupWasmRequestFrameInto(prepared, new Uint8Array(expectedBytes + 1))).toThrow(RangeError);
        }
    });
});

function buildWasmRenderResultFrame(pageJson: string, detailsJson: string, outputJson: string, width = 2, height = 1) {
    const encoder = new TextEncoder();
    const page = encoder.encode(pageJson);
    const details = encoder.encode(detailsJson);
    const output = encoder.encode(outputJson);
    const pixels = new Uint8Array(width * height).fill(200);
    const frame = new Uint8Array(12 + page.byteLength + details.byteLength + 8 + output.byteLength + 24 + pixels.byteLength);
    const view = new DataView(frame.buffer);
    let offset = 0;
    const writeU32 = (value: number) => {
        view.setUint32(offset, value, true);
        offset += 4;
    };
    writeU32(page.byteLength);
    writeU32(details.byteLength);
    writeU32(1);
    frame.set(page, offset);
    offset += page.byteLength;
    frame.set(details, offset);
    offset += details.byteLength;
    writeU32(output.byteLength);
    writeU32(1);
    frame.set(output, offset);
    offset += output.byteLength;
    writeU32(SCAN_CLEANUP_WASM_PLANE_ROLE_COMPOSITE);
    writeU32(SCAN_CLEANUP_WASM_PLANE_KIND_GRAY8);
    writeU32(SCAN_CLEANUP_WASM_PLANE_ENCODING_RAW);
    writeU32(width);
    writeU32(height);
    writeU32(pixels.byteLength);
    frame.set(pixels, offset);
    return frame;
}

describe('scan-cleanup render-page fused orientation details', () => {
    const pageJson = JSON.stringify(pageMetadata());
    const outputJson = JSON.stringify(outputMetadata());
    const validOrientation = {
        detectedDegrees: 90 as const,
        confidence: 0.99,
        hasText: 0.92,
        probabilities: [0.005, 0.99, 0.002, 0.003] as const,
    };

    it('decodes validated fused orientation from detailsJson on render-page and preview decoders', () => {
        const frame = buildWasmRenderResultFrame(pageJson, JSON.stringify({ orientation: validOrientation }), outputJson);
        const pageResult = decodeScanCleanupWasmRenderPageResult(frame);
        const previewResult = decodeScanCleanupWasmRenderPreviewResult(frame);

        expect(pageResult.orientation).toEqual(validOrientation);
        expect(previewResult.orientation).toEqual(validOrientation);
        expect(previewResult.outputs).toHaveLength(1);
    });

    it('omits orientation when detailsJson is empty or orientation is null', () => {
        for (const detailsJson of ['', JSON.stringify({ orientation: null })]) {
            const frame = buildWasmRenderResultFrame(pageJson, detailsJson, outputJson);
            const result = decodeScanCleanupWasmRenderPreviewResult(frame);
            expect(result.orientation).toBeUndefined();
            expect(result.outputs).toHaveLength(1);
        }
    });

    it.each([
        ['malformed JSON', '{not-json'],
        ['non-object JSON', '[]'],
        ['invalid detectedDegrees', JSON.stringify({ orientation: { ...validOrientation, detectedDegrees: 45 } })],
        ['out-of-range confidence', JSON.stringify({ orientation: { ...validOrientation, confidence: 1.5 } })],
        ['negative hasText', JSON.stringify({ orientation: { ...validOrientation, hasText: -0.1 } })],
        ['wrong probabilities length', JSON.stringify({ orientation: { ...validOrientation, probabilities: [1, 0, 0] } })],
        ['extra unknown field', JSON.stringify({ orientation: { ...validOrientation, extra: true } })],
    ])('ignores invalid orientation (%s) without failing preprocessing decode', (_label, detailsJson) => {
        expect(decodeScanCleanupRenderPageOrientationDetails(detailsJson)).toBeUndefined();
        const frame = buildWasmRenderResultFrame(pageJson, detailsJson, outputJson);
        const result = decodeScanCleanupWasmRenderPreviewResult(frame);
        expect(result.orientation).toBeUndefined();
        expect(result.outputs).toHaveLength(1);
    });
});
