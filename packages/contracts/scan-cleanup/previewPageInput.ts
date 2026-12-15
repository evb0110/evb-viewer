import * as v from 'valibot';
import { PDF_RASTER_LIMIT_PRESETS, PDF_RASTER_MAX_RANGE_READ_BYTES, type TPdfRasterQuarterRotation } from '@contracts/pdfRasterJob';
import { SCAN_CLEANUP_INPUT_MAX_ID_BYTES, SCAN_CLEANUP_INPUT_MAX_PATH_BYTES } from '@contracts/scan-cleanup/inputLimits';
import {
    SCAN_CLEANUP_LAYOUT_BY_PAGE_SCHEMA,
    SCAN_CLEANUP_OPTIONS_SCHEMA,
    SCAN_CLEANUP_OWNER_TEXT_SCHEMA,
    SCAN_CLEANUP_PAGE_NUMBER_SCHEMA,
    SCAN_CLEANUP_PAGE_PLAN_EVIDENCE_SCHEMA,
    SCAN_CLEANUP_PAGE_PLAN_MAP_SCHEMA,
    SCAN_CLEANUP_REQUEST_ID_SCHEMA,
    SCAN_CLEANUP_SOURCE_PAGE_METADATA_SCHEMA,
    type IScanCleanupPagePlanEvidence,
    type IScanCleanupSourcePageMetadata,
} from '@contracts/scan-cleanup/ipcRequestCodecs';
import type { TScanCleanupWarningEvent } from '@contracts/scan-cleanup/nativeProtocolV3';

export const SCAN_CLEANUP_PREVIEW_MAX_PIXELS = PDF_RASTER_LIMIT_PRESETS.scanCleanupBasePreview.maxPixels;
export const SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX = PDF_RASTER_LIMIT_PRESETS.scanCleanupBasePreview.maxDimensionPx;
export const SCAN_CLEANUP_PREVIEW_PPM_HEADER_MAX_BYTES = 4_096;
export const SCAN_CLEANUP_PREVIEW_MAX_PPM_BYTES = SCAN_CLEANUP_PREVIEW_MAX_PIXELS * 3 + SCAN_CLEANUP_PREVIEW_PPM_HEADER_MAX_BYTES;
export const SCAN_CLEANUP_PREVIEW_MAX_MRC_TOTAL_BYTES = 16 * 1024 * 1024;
export const SCAN_CLEANUP_PREVIEW_MAX_MRC_MEMORY_BYTES = 128 * 1024 * 1024;
export const SCAN_CLEANUP_PREVIEW_MAX_DPI = 2_400;
export const SCAN_CLEANUP_PREVIEW_MAX_VIEW_ID_BYTES = 128;

const positiveSafeIntSchema = v.pipe(v.number(), v.finite(), v.safeInteger(), v.minValue(1));
const nonNegativeSafeIntSchema = v.pipe(v.number(), v.finite(), v.safeInteger(), v.minValue(0));
const renderBoxSchema = v.picklist(['cropbox', 'mediabox'] as const);

const leaseIdSchema = SCAN_CLEANUP_OWNER_TEXT_SCHEMA(SCAN_CLEANUP_INPUT_MAX_ID_BYTES, 'lease id');
const viewIdSchema = v.pipe(
    SCAN_CLEANUP_OWNER_TEXT_SCHEMA(SCAN_CLEANUP_PREVIEW_MAX_VIEW_ID_BYTES, 'derived view id'),
    v.regex(/^[a-zA-Z0-9_-]+$/u, 'invalid scan-cleanup preview derived view id'),
);

const previewRoiSchema = v.message(
    v.pipe(
        v.strictObject({
            x: nonNegativeSafeIntSchema,
            y: nonNegativeSafeIntSchema,
            width: v.pipe(positiveSafeIntSchema, v.maxValue(SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX)),
            height: v.pipe(positiveSafeIntSchema, v.maxValue(SCAN_CLEANUP_PREVIEW_MAX_DIMENSION_PX)),
        }),
        v.check((roi) => roi.width * roi.height <= SCAN_CLEANUP_PREVIEW_MAX_PIXELS),
    ),
    'invalid scan-cleanup preview source ROI',
);

export type IScanCleanupPreviewSourceRoi = v.InferOutput<typeof previewRoiSchema>;

export interface IScanCleanupPreviewPageInputOptions {
    signal?: AbortSignal;
}

export const SCAN_CLEANUP_PREVIEW_PAGE_FACTS_REQUEST_SCHEMA = v.pipe(
    v.strictObject({
        sourcePdfPath: SCAN_CLEANUP_OWNER_TEXT_SCHEMA(SCAN_CLEANUP_INPUT_MAX_PATH_BYTES, 'source PDF path'),
        ownerId: SCAN_CLEANUP_OWNER_TEXT_SCHEMA(SCAN_CLEANUP_INPUT_MAX_ID_BYTES, 'owner id'),
        documentRevision: SCAN_CLEANUP_OWNER_TEXT_SCHEMA(SCAN_CLEANUP_INPUT_MAX_ID_BYTES, 'document revision'),
        requestId: SCAN_CLEANUP_REQUEST_ID_SCHEMA,
        leaseId: leaseIdSchema,
        leaseGeneration: positiveSafeIntSchema,
        pageNumber: SCAN_CLEANUP_PAGE_NUMBER_SCHEMA,
        options: SCAN_CLEANUP_OPTIONS_SCHEMA,
        layoutByPage: v.exactOptional(SCAN_CLEANUP_LAYOUT_BY_PAGE_SCHEMA),
        layoutDetectionComplete: v.exactOptional(v.boolean()),
        detectionResultStoreId: v.exactOptional(
            SCAN_CLEANUP_OWNER_TEXT_SCHEMA(SCAN_CLEANUP_INPUT_MAX_ID_BYTES, 'detection result store id'),
        ),
        pagePlanEvidenceByPage: v.exactOptional(SCAN_CLEANUP_PAGE_PLAN_MAP_SCHEMA),
        pagePlanEvidence: v.exactOptional(SCAN_CLEANUP_PAGE_PLAN_EVIDENCE_SCHEMA),
        sourcePageMetadata: v.exactOptional(SCAN_CLEANUP_SOURCE_PAGE_METADATA_SCHEMA),
        detail: v.exactOptional(v.boolean()),
    }),
    v.check(
        (request) =>
            (request.pagePlanEvidence === undefined || request.pagePlanEvidence.pageNumber === request.pageNumber) &&
            (request.sourcePageMetadata === undefined || request.sourcePageMetadata.pageNumber === request.pageNumber),
        'invalid scan-cleanup preview page-facts evidence',
    ),
);

export type IScanCleanupPreviewPageFactsRequest = v.InferOutput<typeof SCAN_CLEANUP_PREVIEW_PAGE_FACTS_REQUEST_SCHEMA>;
export const SCAN_CLEANUP_PREVIEW_PAGE_FACTS_ARGS_SCHEMA = v.strictTuple([SCAN_CLEANUP_PREVIEW_PAGE_FACTS_REQUEST_SCHEMA]);

const commonPlaneIdentityEntries = {
    sourcePdfPath: SCAN_CLEANUP_OWNER_TEXT_SCHEMA(SCAN_CLEANUP_INPUT_MAX_PATH_BYTES, 'source PDF path'),
    ownerId: SCAN_CLEANUP_OWNER_TEXT_SCHEMA(SCAN_CLEANUP_INPUT_MAX_ID_BYTES, 'owner id'),
    documentRevision: SCAN_CLEANUP_OWNER_TEXT_SCHEMA(SCAN_CLEANUP_INPUT_MAX_ID_BYTES, 'document revision'),
    requestId: SCAN_CLEANUP_REQUEST_ID_SCHEMA,
    leaseId: leaseIdSchema,
    leaseGeneration: positiveSafeIntSchema,
    inputGeneration: positiveSafeIntSchema,
    pageNumber: SCAN_CLEANUP_PAGE_NUMBER_SCHEMA,
};

const exactRasterPlaneRequestSchema = v.strictObject({
    kind: v.literal('exactRaster'),
    ...commonPlaneIdentityEntries,
    physicalDpi: v.message(
        v.pipe(v.number(), v.finite(), v.gtValue(0), v.maxValue(SCAN_CLEANUP_PREVIEW_MAX_DPI)),
        'invalid scan-cleanup preview physical DPI',
    ),
    renderBox: renderBoxSchema,
    roi: v.exactOptional(previewRoiSchema),
});

const mrcPlaneRequestSchema = v.strictObject({
    kind: v.literal('mrc'),
    ...commonPlaneIdentityEntries,
    renderBox: renderBoxSchema,
});

const mediaViewRangePlaneRequestSchema = v.strictObject({
    kind: v.literal('mediaViewRange'),
    ...commonPlaneIdentityEntries,
    viewId: viewIdSchema,
    offset: nonNegativeSafeIntSchema,
    length: v.message(
        v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_MAX_RANGE_READ_BYTES)),
        'invalid scan-cleanup preview derived-view range length',
    ),
});

export const SCAN_CLEANUP_READ_PREVIEW_SOURCE_PLANE_REQUEST_SCHEMA = v.variant('kind', [
    exactRasterPlaneRequestSchema,
    mrcPlaneRequestSchema,
    mediaViewRangePlaneRequestSchema,
]);

export type TScanCleanupReadPreviewSourcePlaneRequest = v.InferOutput<typeof SCAN_CLEANUP_READ_PREVIEW_SOURCE_PLANE_REQUEST_SCHEMA>;
export const SCAN_CLEANUP_READ_PREVIEW_SOURCE_PLANE_ARGS_SCHEMA = v.strictTuple([SCAN_CLEANUP_READ_PREVIEW_SOURCE_PLANE_REQUEST_SCHEMA]);

export interface IScanCleanupPreviewPageSize {
    pageNumber: number;
    xPoints: number;
    yPoints: number;
    widthPoints: number;
    heightPoints: number;
    rotation: number;
    popplerRotation?: TPdfRasterQuarterRotation | null;
    userUnit?: number;
    mediaXPoints?: number;
    mediaYPoints?: number;
    mediaWidthPoints?: number;
    mediaHeightPoints?: number;
    cropXPoints?: number;
    cropYPoints?: number;
    cropWidthPoints?: number;
    cropHeightPoints?: number;
    renderBox?: 'cropbox' | 'mediabox';
    allImagesPageAligned?: boolean;
    dominantImageWidthPx?: number;
    dominantImageHeightPx?: number;
    dominantImageWidthPoints?: number;
    dominantImageHeightPoints?: number;
}

export interface IScanCleanupPreviewDominantRaster {
    dpi: number;
    width: number;
    height: number;
    hasBilevelLayer?: boolean;
    hasDominantBilevelLayer?: boolean;
    backgroundDpi?: number;
}

export interface IScanCleanupPreviewPageComplexity {
    pagePixels: number;
    hasTransparencyGroup: boolean;
    inventoryComplete: boolean;
    largestImagesDecodedBytes: readonly [number, number];
}

export interface IScanCleanupSerializedPaperCohortTally {
    total: number;
    tallestHeightPoints: number;
    cohorts: Array<
        readonly [
            string,
            {
                count: number;
                rect: {
                    widthPoints: number;
                    heightPoints: number;
                };
            },
        ]
    >;
}

export interface IScanCleanupSerializedCroppedOutput {
    pageNumber: number;
    half: 'full' | 'left' | 'right';
    widthPoints: number;
    heightPoints: number;
}

export interface IScanCleanupSerializedCroppedCohort {
    count: number;
    widthPoints: number;
    heightPoints: number;
    widths: Array<readonly [number, { count: number; max: number }]>;
    heights: Array<readonly [number, { count: number; max: number }]>;
    widest: IScanCleanupSerializedCroppedOutput[];
    tallest: IScanCleanupSerializedCroppedOutput[];
}

export interface IScanCleanupSerializedCanvasSummaryBucket {
    count: number;
    hasContinuousTone: boolean;
    largestOutputRect: { widthPoints: number; heightPoints: number } | null;
    paperCohorts: IScanCleanupSerializedPaperCohortTally;
    croppedPaperCohorts: IScanCleanupSerializedPaperCohortTally;
    croppedCohorts: Array<readonly [string, IScanCleanupSerializedCroppedCohort]>;
}

export interface IScanCleanupSerializedCanvasAccumulator {
    producedPageCount: number;
    unclassifiedAutomaticPageCount: number;
    forced: IScanCleanupSerializedCanvasSummaryBucket;
    automaticSingle: IScanCleanupSerializedCanvasSummaryBucket;
    automaticSpread: IScanCleanupSerializedCanvasSummaryBucket;
    automaticUnclassified: IScanCleanupSerializedCanvasSummaryBucket;
    firstObservedAutomaticShare: 1 | 2 | null;
}

export type TScanCleanupPreviewPageInputUnavailableReason = 'lease-expired' | 'source-stale' | 'tools-unavailable' | 'canceled';

export type TScanCleanupPreviewPageFactsResult =
    | {
          status: 'ok';
          inputGeneration: number;
          totalPages: number;
          pageSize?: IScanCleanupPreviewPageSize | undefined;
          previewDpi: number;
          pageSourceDpi?: number | undefined;
          facingPair: boolean;
          pagePlanEvidence?: IScanCleanupPagePlanEvidence | undefined;
          sourcePageMetadata?: IScanCleanupSourcePageMetadata | undefined;
          dominantRaster?: IScanCleanupPreviewDominantRaster | undefined;
          selectedBox: 'cropbox' | 'mediabox';
          canvasAccumulator?: IScanCleanupSerializedCanvasAccumulator | undefined;
          /** Older desktop hosts sent this hint. Page size no longer selects a quality mode. */
          rasterizedByMatching?: boolean;
          sourceDpiCandidate?: number | null | undefined;
          sourceRasterDetected: boolean;
          warningEvents: TScanCleanupWarningEvent[];
          complexity?: IScanCleanupPreviewPageComplexity | undefined;
      }
    | {
          status: 'unavailable';
          reason: TScanCleanupPreviewPageInputUnavailableReason;
          detail?: string | undefined;
      };

export interface IScanCleanupPreviewDerivedMediaViewDescriptor {
    viewId: string;
    byteLength: number;
}

export type TScanCleanupPreviewMrcMaskDecode = 'default' | 'inverted';

export type TScanCleanupReadPreviewSourcePlaneResult =
    | {
          kind: 'exactRaster';
          status: 'rendered';
          ppm: Uint8Array;
          width: number;
          height: number;
          dpi: number;
      }
    | {
          kind: 'exactRaster';
          status: 'declined';
          reason: string;
          mediaView?: IScanCleanupPreviewDerivedMediaViewDescriptor | undefined;
      }
    | {
          kind: 'exactRaster';
          status: 'unavailable';
          reason: TScanCleanupPreviewPageInputUnavailableReason;
          detail?: string | undefined;
      }
    | {
          kind: 'mrc';
          status: 'extracted';
          backgroundDpi: number;
          foregroundDpi: number;
          foregroundWidth: number;
          foregroundHeight: number;
          selectionMaskDecode: TScanCleanupPreviewMrcMaskDecode;
          selection: Uint8Array;
          selectionEncoding: 'raster' | 'jbig2';
          background: Uint8Array;
      }
    | {
          kind: 'mrc';
          status: 'declined';
          reason: string;
      }
    | {
          kind: 'mrc';
          status: 'unavailable';
          reason: TScanCleanupPreviewPageInputUnavailableReason;
          detail?: string | undefined;
      }
    | {
          kind: 'mediaViewRange';
          status: 'ok';
          bytes: Uint8Array;
          offset: number;
          totalByteLength: number;
      }
    | {
          kind: 'mediaViewRange';
          status: 'unavailable';
          reason: TScanCleanupPreviewPageInputUnavailableReason | 'view-retired';
          detail?: string | undefined;
      };
