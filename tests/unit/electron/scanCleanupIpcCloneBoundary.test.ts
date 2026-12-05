import {describe, expect, it, vi} from 'vitest';
import type {IpcRenderer} from 'electron';
import {isReactive, reactive} from 'vue';
import type {IScanCleanupOptions, IScanCleanupPreviewResult} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {requireDocumentRef} from '@contracts/documentRef';
import {requirePageNumber} from '@contracts/pageNumbers';
import {requireJobId, requireRequestId} from '@contracts/shared';
import {
    FULL_SCAN_CLEANUP_SUPPORT,
    SCAN_CLEANUP_PLATFORM_FEATURE,
    type IScanCleanupInvokeMap,
} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {createDefaultScanCleanupSettingsFile} from '@contracts/scan-cleanup/scanCleanupSettings';
import {createPlatformFeaturePreloadClient} from '@electron/preload/ipcClient';
import type {TScanCleanupDetectionJobState} from '@contracts/scan-cleanup/ipc';
import {projectScanCleanupDetectionStateForRenderer} from '@contracts/scan-cleanup/projectScanCleanupDetectionStateForRenderer';
import {SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA} from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';
import {createEpochMs} from '@contracts/timestamps';
import * as v from 'valibot';

const SCAN_CLEANUP_CHANNELS = SCAN_CLEANUP_PLATFORM_FEATURE.invokeChannels;

const owner = {
    ownerId: 'workspace-owner',
    documentRevision: 'revision-7',
};

const plainOptions: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'bw',
    readingOrder: 'ltr',
    thickness: 1,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 4,
        topMm: 4,
        rightMm: 4,
        bottomMm: 4,
    },
    despeckle: true,
    skipBlankPages: false,
    pageOverrides: {
        '2': {
            rotationDegrees: 90,
            layoutOverride: 'spread',
            excluded: false,
            manualSplit: {
                xNormalized: 0.43,
                rotationDegrees: 90,
            },
            manualContentBoxes: {
                left: {
                    xNormalized: 0.03,
                    yNormalized: 0.05,
                    widthNormalized: 0.4,
                    heightNormalized: 0.8,
                    rotationDegrees: 90,
                },
            },
            placementOverrides: {left: 'bottom-right'},
        },
    },
};

const documentPrior = {
    dominantLayout: 'two-page-spread' as const,
    cutterRatioMedian: 0.51,
    clusterDims: {
        widthPx: 2400,
        heightPx: 1700,
    },
    agreementStrength: 0.87,
};

function previewResult(): IScanCleanupPreviewResult {
    return {
        pageNumber: requirePageNumber(2),
        totalPages: 12,
        rawImageData: new Uint8Array([1]),
        rawWidthPx: 2400,
        rawHeightPx: 1700,
        pageMetadata: {
            layoutClassification: 'two-page-spread',
            layoutConfidence: 0.87,
            cutterXPx: 1224,
            rotationDegrees: 90,
            canvasScope: 'document',
            excluded: false,
            blankOutputsSkipped: 0,
            tier1Verdict: 'single-uncut-page',
            reconciled: true,
            clusterAgreement: 0.87,
        },
        outputs: [
            {
                imageData: new Uint8Array([2]),
                metadata: {
                    half: 'left',
                    layoutClassification: 'two-page-spread',
                    layoutConfidence: 0.87,
                    sourceRegion: {
                        xPx: 0,
                        yPx: 0,
                        widthPx: 1224,
                        heightPx: 1700,
                    },
                    contentBox: null,
                    cropRect: {
                        xPx: 0,
                        yPx: 0,
                        widthPx: 1224,
                        heightPx: 1700,
                    },
                    appliedMargins: {
                        leftPx: 0,
                        topPx: 0,
                        rightPx: 0,
                        bottomPx: 0,
                    },
                    outputWidthPx: 1224,
                    outputHeightPx: 1700,
                    canvasWidthPx: 1224,
                    canvasHeightPx: 1700,
                    canvasPolicy: 'strict-maximum',
                    canvasOverflow: false,
                    matchedCanvasTargetWidthPx: 1224,
                    matchedCanvasTargetHeightPx: 1700,
                    matchedCanvasTargetWidthPoints: null,
                    matchedCanvasTargetHeightPoints: null,
                    matchedCanvasContentWidthPx: null,
                    matchedCanvasContentHeightPx: null,
                    matchedCanvasOpticalContentLeftPx: null,
                    matchedCanvasOpticalContentRightPx: null,
                    placementOffsetXPx: 0,
                    placementOffsetYPx: 0,
                    forwardTransform: {
                        matrix: [
                            [1, 0, 0],
                            [0, 1, 0],
                            [0, 0, 1],
                        ],
                    },
                    cutterXPx: 1224,
                    inputWidthPx: 2400,
                    inputHeightPx: 1700,
                    rotationDegrees: 90,
                    canvasScope: 'document',
                    resamplePasses: 1,
                    rasterScaleLimited: false,
                    warnings: [],
                },
            },
        ],
    };
}

type TScanCleanupChannel = keyof IScanCleanupInvokeMap;

const responses: {[TChannel in TScanCleanupChannel]: unknown} = {
    [SCAN_CLEANUP_CHANNELS.preview]: previewResult(),
    [SCAN_CLEANUP_CHANNELS.resolvePlacementAnchorCalibration]: {
        summary: {
            schemaVersion: 1,
            sampleCount: 0,
            referenceHeightPoints: 0,
            toleranceNormalized: 0,
            topEdgeNormalized: 0,
            identity: {
                documentRevision: 'revision-7',
                detectionSignature: 'detection-1',
                calibrationSignature: 'calibration-1',
            },
            clusters: [],
        },
        placementAnchors: {},
    },
    [SCAN_CLEANUP_CHANNELS.cancelPreview]: true,
    [SCAN_CLEANUP_CHANNELS.detectAll]: {
        started: true,
        jobId: 'detect-1',
    },
    [SCAN_CLEANUP_CHANNELS.cancelDetection]: true,
    [SCAN_CLEANUP_CHANNELS.getDetectionJobState]: null,
    [SCAN_CLEANUP_CHANNELS.subscribeDetectionJob]: null,
    [SCAN_CLEANUP_CHANNELS.start]: {
        started: true,
        jobId: 'cleanup-1',
        outputPdfPath: '/documents/cleaned.pdf',
    },
    [SCAN_CLEANUP_CHANNELS.cancel]: true,
    [SCAN_CLEANUP_CHANNELS.getJobState]: null,
    [SCAN_CLEANUP_CHANNELS.subscribeJob]: null,
    [SCAN_CLEANUP_CHANNELS.reconnectJob]: null,
    [SCAN_CLEANUP_CHANNELS.pruneGeneratedOutputs]: 2,
    [SCAN_CLEANUP_CHANNELS.getPendingCompletedOutputs]: [],
    [SCAN_CLEANUP_CHANNELS.acknowledgeCompletedOutputs]: undefined,
    [SCAN_CLEANUP_CHANNELS.getSettings]: createDefaultScanCleanupSettingsFile(),
    [SCAN_CLEANUP_CHANNELS.updateSettings]: createDefaultScanCleanupSettingsFile(),
};

describe('scan-cleanup IPC structured-clone contract', () => {
    it('encodes legacy requests for structured clone and forwards main responses', async () => {
        const reactiveOptions = reactive(structuredClone(plainOptions));
        const documentPriorByPage = reactive(new Map([[2, documentPrior]]));
        const reactiveDocumentPrior = documentPriorByPage.get(2)!;
        const reactiveOwner = reactive({...owner});
        expect(isReactive(reactiveDocumentPrior)).toBe(true);

        const regressedPreviewPayload = {
            ...owner,
            sourcePdfPath: '/documents/source.pdf',
            pageNumber: 2,
            options: plainOptions,
            documentPrior: reactiveDocumentPrior,
        };
        expect(() => structuredClone(regressedPreviewPayload)).toThrow();

        const encodedByChannel = new Map<string, unknown[]>();
        const ipcRenderer = {
            invoke: vi.fn(async (channel: string, ...args: unknown[]) => {
                if (!(channel in responses)) {
                    throw new Error(`Unexpected scan-cleanup IPC channel: ${channel}`);
                }
                const boundaryPayload = structuredClone(args);
                encodedByChannel.set(channel, boundaryPayload);
                return structuredClone(responses[channel as TScanCleanupChannel]);
            }),
            on: vi.fn(),
            removeListener: vi.fn(),
            send: vi.fn(),
        } satisfies Pick<IpcRenderer, 'invoke' | 'on' | 'removeListener' | 'send'>;
        const client = createPlatformFeaturePreloadClient(ipcRenderer, SCAN_CLEANUP_PLATFORM_FEATURE, {
            getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
        });

        const forwardedResponses = await Promise.all([
            client.preview({
                ...owner,
                requestId: requireRequestId('clone-boundary-preview'),
                sourcePdfPath: '/documents/source.pdf',
                pageNumber: requirePageNumber(2),
                options: reactiveOptions,
                documentPrior: reactiveDocumentPrior,
                visible: true,
            }),
            client.cancelPreview({
                ...reactiveOwner,
                sourcePdfPath: '/documents/source.pdf',
                invalidateRawCache: false,
            }),
            client.resolvePlacementAnchorCalibration!({
                ...reactiveOwner,
                sourcePdfPath: '/documents/source.pdf',
                detectionResultStoreId: 'store-1',
                options: reactiveOptions,
                pageNumber: requirePageNumber(2),
            }),
            client.detectAll({
                ...reactiveOwner,
                sourcePdfPath: '/documents/source.pdf',
                options: reactiveOptions,
            }),
            client.cancelDetection(requireJobId('detect-1'), reactiveOwner),
            client.getDetectionJobState(requireJobId('detect-1'), reactiveOwner),
            client.subscribeDetectionJob(requireJobId('detect-1'), reactiveOwner),
            client.start({
                ...reactiveOwner,
                sourcePdfPath: '/documents/source.pdf',
                options: reactiveOptions,
                sourcePageNumbers: [requirePageNumber(2), requirePageNumber(4)],
            }),
            client.cancel(requireJobId('cleanup-1'), reactiveOwner),
            client.getJobState(requireJobId('cleanup-1'), reactiveOwner),
            client.subscribeJob(requireJobId('cleanup-1'), reactiveOwner),
            client.reconnectJob(requireJobId('cleanup-1'), reactiveOwner),
            client.pruneGeneratedOutputs(),
            client.getPendingCompletedOutputs!(),
            client.acknowledgeCompletedOutputs!([requireDocumentRef('/documents/cleaned.pdf')]),
            client.getSettings!({}),
            client.updateSettings!({}),
        ]);

        expect(encodedByChannel.size).toBe(Object.keys(SCAN_CLEANUP_CHANNELS).length);
        for (const encoded of encodedByChannel.values()) {
            expect(() => structuredClone(encoded)).not.toThrow();
            expect(isReactive(encoded)).toBe(false);
        }
        expect(encodedByChannel.get(SCAN_CLEANUP_CHANNELS.preview)?.[0]).toMatchObject({
            documentPrior,
            options: plainOptions,
            visible: true,
        });
        for (const response of forwardedResponses) {
            expect(() => structuredClone(response)).not.toThrow();
        }
        expect(forwardedResponses[0]).toEqual(responses[SCAN_CLEANUP_CHANNELS.preview]);
    });
});

describe('scan cleanup detection state crossing into the renderer', () => {
    it('keeps the size review and every page review fact of a document past the result window, clone-safe', () => {
        const cohortConflict = {
            expectedClassification: 'spread' as const,
            supportCount: 400,
            consideredCount: 410,
            reason: 'no-safe-cutter' as const,
        };
        const results = Array.from({length: 2_000}, (_, index) => ({
            pageNumber: requirePageNumber(index + 1),
            classification: 'single-uncut-page' as const,
            confidence: 0.4,
            cutterXPx: null,
            tier1Verdict: 'single-uncut-page' as const,
            reconciled: false,
            clusterAgreement: -0.8,
            documentPrior: null,
            layoutDecisionBasis: 'abstention-fallback' as const,
            firstPassConfidence: 0.1,
            cohortConflict,
            suggestedKeepHalf: {side: 'right' as const, cutterRatio: 0.45},
        }));
        const matchedSizeReview = v.parse(SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA, {
            identity: {ownerId: 'owner', documentRevision: 'revision', matchedSizeSignature: 'signature'},
            appliedPolicy: 'cropped-matched',
            settled: true,
            targetWidthPoints: 471.6,
            targetHeightPoints: 685.9,
            referenceWidthPoints: 446.4,
            referenceHeightPoints: 660.2,
            entries: [{pageNumber: 3, half: 'whole', axes: 'width', role: 'fitted-to-canvas', widthPoints: 890.2, heightPoints: 660.2}],
            totalCount: 70,
        });
        const state: TScanCleanupDetectionJobState = {
            jobId: requireJobId('job'),
            status: 'completed',
            progress: {stage: 'detecting', completedUnits: 2_000, totalUnits: 2_000, percent: 100},
            resultCount: 2_000,
            reviewEvidence: [
                {
                    pageNumber: requirePageNumber(3),
                    confidence: 0.4,
                    classification: 'single-uncut-page',
                    decisionBasis: 'abstention-fallback',
                    cohortConflict,
                },
            ],
            matchedSizeReview,
            results,
            updatedAtMs: createEpochMs(),
        };
        const projected = structuredClone(projectScanCleanupDetectionStateForRenderer(state));
        expect(projected.results).toHaveLength(256);
        expect(projected.matchedSizeReview).toEqual(matchedSizeReview);
        expect(projected.reviewEvidence).toEqual(state.reviewEvidence);
        expect(projected.results.at(-1)).toMatchObject({
            pageNumber: 2_000,
            layoutDecisionBasis: 'abstention-fallback',
            firstPassConfidence: 0.1,
            cohortConflict,
            suggestedKeepHalf: {side: 'right', cutterRatio: 0.45},
        });
    });
});
