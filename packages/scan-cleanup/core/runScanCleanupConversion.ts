import { constants as fsConstants } from 'fs';
import { access, copyFile, link, mkdtemp, open, readFile, rename, rm, stat, writeFile } from 'fs/promises';
import { randomUUID } from 'crypto';
import { basename, dirname, join } from 'path';
import type {
    INativeScanCleanupInkCalibrationPageV3,
    INativeScanCleanupPageV3,
    INativeScanCleanupPageMetadataV3,
    IScanCleanupSourcePageMetadata,
    TNativeScanCleanupDocumentInkPriorV3,
    TNativeScanCleanupProgressV3,
    TScanCleanupProgress,
    TScanCleanupSummary,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { isAbortError } from '@contracts/isAbortError';
import { getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';
import {
    decodeNativeScanCleanupOutputMetadataJson,
    decodeNativeScanCleanupPageMetadataJson,
} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import type { IScanCleanupRuntimePolicy } from '@contracts/resourcePolicies';
import * as v from 'valibot';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { isErrnoException, isRecord } from '@contracts/runtimeGuards';
import {
    normalizeScanCleanupUserUnit,
    resolveSourceDpi,
    scaleDetectedPageRasterForUserUnit,
    type IDetectedPageRaster,
    type IRunScanCleanupPipelineDependencies,
    type IRunScanCleanupPipelineRequest,
    type IScanCleanupExecutedEngineModule,
    type IScanCleanupWorkerPaths,
    type IScanCleanupOutputPageForSummary,
    type IScanCleanupOutputMapping,
    type IScanCleanupProvenanceInputs,
    type IScanCleanupRepresentationReport,
    type IPdfMrcLayers,
    type IPdfPageSize,
    SCAN_CLEANUP_HOST_RASTER_SENTINEL,
    type IScanCleanupPageRasterSource,
    type IScanCleanupRasterProducerIdentity,
    type IPdfPageSizeChunk,
    type TScanCleanupLog,
    type TScanCleanupRasterBackend,
} from '@evb/scan-cleanup/core/types';
import type { TScanCleanupPageScope } from '@evb/scan-cleanup/core/pageScope';
import {
    collectScanCleanupPageScopeBatch,
    iterateScanCleanupPageBatches,
    mapScanCleanupRasterPages,
    SCAN_CLEANUP_STREAMING_BATCH_PAGES,
} from '@evb/scan-cleanup/core/pageBatches';
import {
    buildScanCleanupCheckpointWitness,
    computeScanCleanupBatchCheckpointSignature,
    computeScanCleanupRasterRecipeDigest,
    computeScanCleanupRenderPlanSignature,
    isHostWasmPdfImageCombinePath,
    openScanCleanupConversionCheckpoint,
    resolveScanCleanupCheckpointNativeToolIdentity,
    type IScanCleanupConversionCheckpoint,
    type IScanCleanupExpectedPageRasterBackends,
    type IScanCleanupPageArtifactInput,
} from '@evb/scan-cleanup/core/conversionCheckpoint';
import { runBoundedRasterProducerConsumer } from '@evb/scan-cleanup/core/streamingRasterHandoff';
import {
    prepareScanCleanupBatchPopplerPdf,
    probeScanCleanupPopplerPageGuardrail,
    renderScanCleanupConversionPageRasters,
    resolveScanCleanupHostPageGeometry,
    resolveScanCleanupStreamingRenderLimits,
    type IScanCleanupClaimedRetainedAnalysisRaster,
    type IScanCleanupClaimRetainedAnalysisRasterInput,
    type TScanCleanupClaimRetainedAnalysisRaster,
} from '@evb/scan-cleanup/core/policy/scanCleanupPopplerRenderPlan';
import { withPhysicalPageRasterSource } from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {
    countConfirmedBlankSources,
    createScanCleanupEmptyOutputError,
    ScanCleanupAllBlankError,
    ScanCleanupContractError,
    ScanCleanupInsufficientScratchError,
    ScanCleanupMissingOutputError,
    ScanCleanupNativeToolUnavailableError,
    ScanCleanupPdfValidationError,
    ScanCleanupStreamingEvidenceError,
} from '@evb/scan-cleanup/core/errors';
import { createPdfCombineProgressHandler } from '@evb/scan-cleanup/core/createPdfCombineProgressHandler';
import {
    buildScanCleanupCompactManifest,
    isScanCleanupCliFallbackSentinel,
    serializeLegacyScanCleanupCompactManifest,
    serializeScanCleanupCompactManifest,
} from '@evb/scan-cleanup/core/compactManifest';
import { buildScanCleanupTextLayerPlanFromPageSizeMap } from '@evb/scan-cleanup/core/sourceTextLayer';
import { buildScanCleanupStampBuildIds, hashScanCleanupNativeBinarySha256s } from '@evb/scan-cleanup/core/buildManifest';
import {
    buildScanCleanupProvenanceStamp,
    decodeScanCleanupProvenanceStamp,
    encodeScanCleanupProvenanceStampHex,
    type IBuildScanCleanupProvenanceStampInput,
    type TScanCleanupProvenanceStamp,
} from '@evb/scan-cleanup/core/provenanceStamp';
import { sha256ScanCleanupFile } from '@evb/scan-cleanup/core/sha256ScanCleanupFile';
import { PdfPageSizeStore, type IPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import { buildRunnableNativeScanCleanupManifest } from '@evb/scan-cleanup/core/policy/buildRunnableNativeScanCleanupManifest';
import {
    resolveScanCleanupDocumentGuardrail,
    resolveScanCleanupPipelineMaxPixels,
    resolveScanCleanupPlannedDpi,
    SCAN_CLEANUP_SIZE_PROBE_DPI,
} from '@evb/scan-cleanup/core/policy/effectiveOptions';
import {
    assertScanCleanupCompactSourceBudget,
    resolveScanCleanupCompactSourceBudget,
    resolveSourceMrcLayerRejection,
} from '@evb/scan-cleanup/core/policy/scanCleanupRepresentationPolicy';
import { readPbmDimensions, readPgmDimensions, readPpmDimensions } from '@evb/scan-cleanup/core/rasterLayerDimensions';
import {
    createEmptyScanCleanupSummary,
    createScanCleanupActivePageTracker,
    createScanCleanupSummaryWarningReporter,
    type TEmitScanCleanupProgress,
} from '@evb/scan-cleanup/core/createScanCleanupProgressReporter';
import {
    buildScanCleanupConversionProvenanceStamp,
    coordinateScanCleanupConversion,
    createScanCleanupRenderedPageReducer,
    resolveScanCleanupRenderedPage,
    type IScanCleanupProducedOutput,
    type TForEachScanCleanupConversionBatch,
} from '@evb/scan-cleanup/core/coordinateScanCleanupConversion';
import {
    logRasterHandoff,
    estimateRawRasterBytes,
    resolveCombineOutputByteCap,
    resolveScanCleanupCombineEnv,
    resolveRasterHandoff,
    resolveScanCleanupScratchAdmission,
    resolveStreamingRasterHandoffBudget,
    type IScanCleanupRasterHandoffPlan,
} from '@evb/scan-cleanup/core/resolveRasterHandoff';
import { preserveScanCleanupJsonEvidence } from '@evb/scan-cleanup/core/preserveScanCleanupJsonEvidence';
import { runLosslessScanCleanup } from '@evb/scan-cleanup/core/runLosslessScanCleanup';
import { DETECTION_DPI } from '@evb/scan-cleanup/core/detection';
import {
    createEmptyPageRasterSource,
    createPageGeometryRasterSource,
    describeScanCleanupFinalPage,
    planScanCleanupFinalPages,
    resolveScanCleanupSourceMrcCandidacy,
    withBoundedDetectionFields,
    type TScanCleanupDocumentCanvas,
    type TScanCleanupFinalPagePlan,
} from '@evb/scan-cleanup/core/scanCleanupConversionPlan';
import { createScanCleanupPageRasterSource } from '@evb/scan-cleanup/core/sourceDpiDetection';
import { createScanCleanupScratchDir } from '@evb/scan-cleanup/core/scratchCleanup';
import { describePageNumbers } from '@evb/scan-cleanup/core/policy/scanCleanupWarningEvents';
import {
    SCAN_CLEANUP_ASSEMBLY_STEP_TIMEOUT_MS,
    assembleWithCompactSourcePages,
    type IRenderedCleanupOutputPage,
} from '@evb/scan-cleanup/core/assembleCompactScanCleanupPages';
import {
    buildScanCleanupOutputMappings,
    buildScanCleanupRepresentationPage,
    planScanCleanupCombinePage,
    serializeScanCleanupCombinePage,
} from '@evb/scan-cleanup/core/scanCleanupOutputComposition';
import { overlayScanCleanupTextLayerAndMeasure } from '@evb/scan-cleanup/core/overlayScanCleanupTextLayerAndMeasure';
import {
    appendJsonLine,
    collectSourceText,
    emptyScanCleanupBatchReport,
    inspectSkippedScanCleanupSourceText,
    type IScanCleanupSourceTextSink,
    mergeScanCleanupPdfPathSidecar,
    readJsonLines,
} from '@evb/scan-cleanup/core/streamingSidecars';
export { reportScanCleanupNativeWarnings } from '@evb/scan-cleanup/core/scanCleanupOutputComposition';
export type {
    IRunScanCleanupPipelineDependencies,
    IRunScanCleanupPipelineRequest,
    IScanCleanupProvenanceInputs,
    IScanCleanupWorkerPaths,
} from '@evb/scan-cleanup/core/types';
export type {
    IScanCleanupClaimedRetainedAnalysisRaster,
    IScanCleanupClaimRetainedAnalysisRasterInput,
    TScanCleanupClaimRetainedAnalysisRaster,
};

const retainedAnalysisRasterClaimersByScratchDir = new Map<string, TScanCleanupClaimRetainedAnalysisRaster>();

/**
 * Binds an optional retained-analysis-raster claimer to a run's unique scratch
 * directory so desktop conversion can reuse matching canonical analysis rasters
 * without altering the transport signature between service and worker helpers.
 */
export function registerScanCleanupRetainedAnalysisRasterClaimer(
    scratchDir: string,
    claimer: TScanCleanupClaimRetainedAnalysisRaster,
): () => void {
    retainedAnalysisRasterClaimersByScratchDir.set(scratchDir, claimer);
    return () => {
        if (retainedAnalysisRasterClaimersByScratchDir.get(scratchDir) === claimer) {
            retainedAnalysisRasterClaimersByScratchDir.delete(scratchDir);
        }
    };
}

const FALLBACK_MIXED_LAYER_PPM = Uint8Array.from([0x50, 0x36, 0x0a, 0x31, 0x20, 0x31, 0x0a, 0x32, 0x35, 0x35, 0x0a, 0xff, 0xff, 0xff]);

// Two output slots retain a composite PNG, a full RGB background and bounded
// bilevel/alpha planes. Six RGB equivalents per source page covers those files
// and their small metadata and encoding overhead conservatively.
const SCAN_CLEANUP_NATIVE_OUTPUT_RASTER_EQUIVALENTS = 6;
// Keep an overflowed per-page output estimate finite while leaving room for a
// complete bounded batch and its fixed merge working set to remain a safe
// integer. A finite estimate lets scratch admission report a real shortfall
// instead of treating the batch as unmeasurable and admitting it.
const SCAN_CLEANUP_UNMEASURABLE_OUTPUT_SCRATCH_BYTES = Math.floor(Number.MAX_SAFE_INTEGER / (SCAN_CLEANUP_STREAMING_BATCH_PAGES * 4));
const PAGE_GEOMETRY_SIDECAR_FORMAT = 'evb-scan-cleanup-page-geometry';
const PAGE_GEOMETRY_SIDECAR_SCHEMA_VERSION = 1;
// Must match `native/scan-cleanup/src/ink_consistency.rs::MINIMUM_PRIOR_PAGES`.
const MINIMUM_DOCUMENT_INK_PRIOR_PAGES = 12;

function collectEligibleInkCalibrationPages(pages: readonly INativeScanCleanupPageV3[]): INativeScanCleanupInkCalibrationPageV3[] {
    const eligible: INativeScanCleanupInkCalibrationPageV3[] = [];
    for (const page of pages) {
        if (
            typeof page.trustedForegroundMaskPath === 'string' &&
            typeof page.trustedMrcBackgroundPath === 'string' &&
            page.options.outputMode === 'bw' &&
            page.options.sourceHasBilevelLayer === true &&
            (page.options.thickness ?? 0) === 0
        ) {
            eligible.push({
                sourcePageIndex: page.sourcePageIndex,
                trustedForegroundMaskPath: page.trustedForegroundMaskPath,
                trustedMrcBackgroundPath: page.trustedMrcBackgroundPath,
                maxPixels: page.options.maxPixels,
                maxDimensionPx: page.options.maxDimensionPx,
            });
        }
    }
    return eligible;
}

type TScanCleanupDpiDetails = IScanCleanupPageRasterSource;

function decodePageGeometrySidecarPage(value: unknown, expectedPageNumber: number): IPdfPageSize {
    if (value === null || typeof value !== 'object') {
        throw new Error('Scan cleanup page-geometry sidecar contains a non-object page');
    }
    const page = value as Partial<IPdfPageSize>;
    const { pageNumber, xPoints, yPoints, widthPoints, heightPoints, rotation } = page;
    if (
        pageNumber !== expectedPageNumber ||
        !Number.isSafeInteger(pageNumber) ||
        pageNumber < 1 ||
        !Number.isFinite(xPoints) ||
        !Number.isFinite(yPoints) ||
        !Number.isFinite(widthPoints) ||
        !Number.isFinite(heightPoints) ||
        (widthPoints ?? 0) <= 0 ||
        (heightPoints ?? 0) <= 0 ||
        !Number.isFinite(rotation)
    ) {
        throw new Error(`Scan cleanup page-geometry sidecar has invalid geometry for page ${String(expectedPageNumber)}`);
    }
    // The sidecar is untrusted JSON, so its declared render-box union is a
    // claim to verify rather than a guarantee the compiler may rely on.
    const renderBox: unknown = page.renderBox;
    if (renderBox !== undefined && renderBox !== 'cropbox' && renderBox !== 'mediabox') {
        throw new Error(`Scan cleanup page-geometry sidecar has an invalid render box for page ${String(expectedPageNumber)}`);
    }
    return page as IPdfPageSize;
}

async function* readPageGeometrySidecarChunks(path: string, signal: AbortSignal): AsyncGenerator<IPdfPageSizeChunk> {
    let pageCount: number | null = null;
    let expectedPageNumber = 1;
    let chunkIndex = 0;
    let chunkPages: IPdfPageSize[] = [];
    for await (const value of readJsonLines(path, signal)) {
        if (pageCount === null) {
            if (
                value === null ||
                typeof value !== 'object' ||
                (value as { format?: unknown }).format !== PAGE_GEOMETRY_SIDECAR_FORMAT ||
                (value as { schemaVersion?: unknown }).schemaVersion !== PAGE_GEOMETRY_SIDECAR_SCHEMA_VERSION ||
                !Number.isSafeInteger((value as { pageCount?: unknown }).pageCount) ||
                (value as { pageCount: number }).pageCount < 1
            ) {
                throw new Error('Scan cleanup page-geometry sidecar has an invalid header');
            }
            pageCount = (value as { pageCount: number }).pageCount;
            continue;
        }
        if (expectedPageNumber > pageCount) {
            throw new Error('Scan cleanup page-geometry sidecar contains too many pages');
        }
        chunkPages.push(decodePageGeometrySidecarPage(value, expectedPageNumber));
        expectedPageNumber += 1;
        if (chunkPages.length >= SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
            yield {
                pageCount,
                chunkIndex,
                firstPageNumber: expectedPageNumber - chunkPages.length,
                offset: 0,
                byteLength: 0,
                pages: chunkPages,
            };
            chunkPages = [];
            chunkIndex += 1;
        }
    }
    if (pageCount === null || expectedPageNumber - 1 !== pageCount) {
        throw new Error('Scan cleanup page-geometry sidecar ended before its declared page count');
    }
    if (chunkPages.length > 0) {
        yield {
            pageCount,
            chunkIndex,
            firstPageNumber: expectedPageNumber - chunkPages.length,
            offset: 0,
            byteLength: 0,
            pages: chunkPages,
        };
    }
}

function createPageSizeStoreFromGeometrySidecar(path: string, signal: AbortSignal) {
    return new PdfPageSizeStore(() => readPageGeometrySidecarChunks(path, signal));
}

/** Build a bounded source from supplied detection metadata without copying all pages. */
function createPageSizeStoreFromMetadata(
    metadataByPage: Partial<Record<string, IScanCleanupSourcePageMetadata>>,
    documentPageCount: number,
) {
    return new PdfPageSizeStore(async function* () {
        // Keep this adapter's execution asynchronous like the native sidecar
        // reader. It consumes supplied detection metadata for bounded runs.
        await Promise.resolve();
        let chunkIndex = 0;
        for (let firstPageNumber = 1; firstPageNumber <= documentPageCount; firstPageNumber += SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
            const pages: IPdfPageSize[] = [];
            const lastPageNumber = Math.min(documentPageCount, firstPageNumber + SCAN_CLEANUP_STREAMING_BATCH_PAGES - 1);
            for (let pageNumber = firstPageNumber; pageNumber <= lastPageNumber; pageNumber += 1) {
                const page = metadataByPage[String(pageNumber)];
                if (page === undefined) {
                    throw new Error(`Scan cleanup metadata has no geometry for page ${String(pageNumber)}`);
                }
                if (page.pageNumber !== pageNumber) {
                    throw new Error(
                        `Scan cleanup conversion received page geometry out of document order: expected page ${String(pageNumber)} at index ${String(pageNumber - 1)}, received page ${String(page.pageNumber)}`,
                    );
                }
                pages.push(page);
            }
            yield {
                pageCount: documentPageCount,
                chunkIndex,
                firstPageNumber,
                offset: 0,
                byteLength: 0,
                pages,
            };
            chunkIndex += 1;
        }
    });
}

async function readOptionalFileSize(path: string) {
    try {
        return (await stat(path)).size;
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return undefined;
        }
        throw error;
    }
}

export async function observeScanCleanupAnalysisReleasePromises(promises: ReadonlyArray<Promise<void>>, log: TScanCleanupLog) {
    const results = await Promise.allSettled(promises);
    for (const result of results) {
        if (result.status === 'rejected') {
            log('warn', `Failed to release scan cleanup analysis raster: ${getErrorMessage(result.reason)}`);
        }
    }
}

async function requirePublishedRasterFile(path: string | undefined, pageNumber: number, role: string) {
    if (path === undefined) {
        throw new ScanCleanupMissingOutputError(pageNumber, path, role, 'no output destination was declared');
    }
    const stats = await stat(path).catch((error: NodeJS.ErrnoException) => {
        throw new ScanCleanupMissingOutputError(pageNumber, path, role, error.message);
    });
    if (!stats.isFile()) {
        throw new ScanCleanupMissingOutputError(pageNumber, path, role, 'path is not a file');
    }
    await access(path, fsConstants.R_OK).catch((error: NodeJS.ErrnoException) => {
        throw new ScanCleanupMissingOutputError(pageNumber, path, role, error.message);
    });
    return path;
}

async function requireProducedRasterFile(
    requirePublishedRaster: NonNullable<IRunScanCleanupPipelineDependencies['requirePublishedRaster']>,
    path: string | undefined,
    pageNumber: number,
    role: string,
) {
    try {
        return await requirePublishedRaster(path, pageNumber, role);
    } catch (error) {
        if (error instanceof ScanCleanupMissingOutputError) {
            throw error;
        }
        throw new ScanCleanupMissingOutputError(pageNumber, path, role, getErrorMessage(error));
    }
}

async function validateStagedPdf(
    qpdfBinary: string,
    stagedPdfPath: string,
    signal: AbortSignal,
    log: TScanCleanupLog,
    runQpdf: IRunScanCleanupPipelineDependencies['runQpdf'],
) {
    let result;
    try {
        result = await runQpdf(
            qpdfBinary,
            { command: 'check', inputPath: stagedPdfPath },
            {
                signal,
                // qpdf exits 3 for a structurally valid file with warnings (for
                // example a repaired dictionary); only hard failures block
                // publication.
                allowedExitCodes: [0, 3],
                commandLabel: 'qpdf(scan-cleanup:publish-structure-check)',
                timeoutMs: SCAN_CLEANUP_ASSEMBLY_STEP_TIMEOUT_MS,
                log,
            },
        );
    } catch (error) {
        if (signal.aborted) {
            throw error;
        }
        throw new ScanCleanupPdfValidationError(stagedPdfPath, getErrorMessage(error));
    }
    signal.throwIfAborted();
    if (result.exitCode === 3) {
        const warnings = [result.stderr, result.stdout]
            .filter((value) => value.length > 0)
            .join('\n')
            .trim();
        log('warn', `Published PDF passed structural validation with qpdf warnings: ${warnings}`);
        return;
    }
    if (result.exitCode !== 0) {
        const detail = [result.stderr, result.stdout]
            .filter((value) => value.length > 0)
            .join('\n')
            .trim();
        throw new ScanCleanupPdfValidationError(
            stagedPdfPath,
            detail.length > 0 ? detail : `qpdf exited with code ${String(result.exitCode)}`,
        );
    }
}

export async function validateScanCleanupBatchSummarySidecar(
    sidecarPath: string,
    expectedBatchCount: number,
    signal: AbortSignal,
    expectedPageScope?: TScanCleanupPageScope,
) {
    let actualBatchCount = 0;
    try {
        if (!Number.isSafeInteger(expectedBatchCount) || expectedBatchCount < 0) {
            throw new Error('declared batch count is invalid');
        }
        if (expectedPageScope !== undefined && expectedPageScope.length === 0) {
            throw new Error('expected page scope is empty');
        }
        for await (const record of readJsonLines(sidecarPath, signal)) {
            if (
                !isRecord(record) ||
                typeof record.batchIndex !== 'number' ||
                !Number.isSafeInteger(record.batchIndex) ||
                typeof record.firstPageNumber !== 'number' ||
                !Number.isSafeInteger(record.firstPageNumber) ||
                typeof record.inputPages !== 'number' ||
                !Number.isSafeInteger(record.inputPages) ||
                typeof record.outputPages !== 'number' ||
                !Number.isSafeInteger(record.outputPages) ||
                record.inputPages < 1 ||
                record.outputPages < 0 ||
                record.summary === null ||
                typeof record.summary !== 'object' ||
                Array.isArray(record.summary)
            ) {
                throw new Error('contains an invalid batch record');
            }
            if (record.batchIndex !== actualBatchCount) {
                throw new Error(`contains out-of-order batch index ${String(record.batchIndex)}`);
            }
            const summary = record.summary as Record<string, unknown>;
            if (
                !Number.isSafeInteger(summary.inputPages) ||
                !Number.isSafeInteger(summary.outputPages) ||
                summary.inputPages !== record.inputPages ||
                summary.outputPages !== record.outputPages
            ) {
                throw new Error('contains a batch summary count mismatch');
            }
            if (expectedPageScope !== undefined) {
                const expectedPageNumbers = collectScanCleanupPageScopeBatch(expectedPageScope, {
                    batchIndex: actualBatchCount,
                    startOffset: actualBatchCount * SCAN_CLEANUP_STREAMING_BATCH_PAGES,
                    endOffsetExclusive: Math.min(expectedPageScope.length, (actualBatchCount + 1) * SCAN_CLEANUP_STREAMING_BATCH_PAGES),
                });
                if (
                    expectedPageNumbers.length === 0 ||
                    record.firstPageNumber !== expectedPageNumbers[0] ||
                    record.inputPages !== expectedPageNumbers.length
                ) {
                    throw new Error('does not match the requested page scope');
                }
            }
            actualBatchCount += 1;
        }
        if (actualBatchCount !== expectedBatchCount) {
            throw new Error(`declared ${String(expectedBatchCount)} batches but contained ${String(actualBatchCount)}`);
        }
    } catch (error) {
        signal.throwIfAborted();
        if (error instanceof ScanCleanupStreamingEvidenceError) {
            throw error;
        }
        throw new ScanCleanupStreamingEvidenceError(sidecarPath, getErrorMessage(error));
    }
}

export async function validateScanCleanupStreamingReport(
    reportPath: string,
    sidecarPath: string,
    expectedBatchCount: number,
    signal: AbortSignal,
    expectedPageScope?: TScanCleanupPageScope,
) {
    try {
        const report: unknown = JSON.parse(await readFile(reportPath, 'utf8'));
        if (!isRecord(report) || typeof report.outputMappingsSidecarPath !== 'string' || typeof report.pagesSidecarPath !== 'string') {
            throw new Error('representation report does not name its record sidecars');
        }
        for (const recordSidecarPath of [report.outputMappingsSidecarPath, report.pagesSidecarPath]) {
            if ((await stat(recordSidecarPath)).size <= 0) {
                throw new Error('representation report sidecar is empty');
            }
        }
        // Read the sidecar again at the publication boundary. The first
        // validation protects assembly, while this second read detects a
        // deletion or truncation that happened while the report was being
        // written and prevents an apparently successful empty report.
        await validateScanCleanupBatchSummarySidecar(sidecarPath, expectedBatchCount, signal, expectedPageScope);
    } catch (error) {
        signal.throwIfAborted();
        if (error instanceof ScanCleanupStreamingEvidenceError) {
            throw error;
        }
        throw new ScanCleanupStreamingEvidenceError(reportPath, getErrorMessage(error));
    }
}

const CHILD_REPRESENTATION_REPORT_SCHEMA = v.custom<IScanCleanupRepresentationReport>(
    (value) =>
        isRecord(value) &&
        value.schemaVersion === 1 &&
        typeof value.sourceBytes === 'number' &&
        typeof value.outputBytes === 'number' &&
        typeof value.outputToSourceByteRatio === 'number' &&
        Array.isArray(value.outputMappings) &&
        Array.isArray(value.pages),
    'Invalid scan cleanup representation report JSON',
);

/** A child's evidence file, or null when the child wrote none (an empty child may not). */
async function readChildJson<T>(path: string, decode: (value: unknown) => T): Promise<T | null> {
    try {
        const parsed: unknown = JSON.parse(await readFile(path, 'utf8'));
        return decode(parsed);
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return null;
        }
        throw error;
    }
}

function offsetOutputOrdinal(mapping: IScanCleanupOutputMapping, offset: number): IScanCleanupOutputMapping {
    return mapping.outputOrdinal === null
        ? mapping
        : {
              ...mapping,
              outputOrdinal: mapping.outputOrdinal + offset,
          };
}

function estimateNativeOutputScratchBytes(guardrail: { width: number; height: number; dpi: number }, renderDpi: number) {
    const width = Math.max(1, Math.ceil((guardrail.width * renderDpi) / guardrail.dpi));
    const height = Math.max(1, Math.ceil((guardrail.height * renderDpi) / guardrail.dpi));
    const outputBytes = width * height * 3 * SCAN_CLEANUP_NATIVE_OUTPUT_RASTER_EQUIVALENTS;
    return Number.isSafeInteger(outputBytes) ? outputBytes : SCAN_CLEANUP_UNMEASURABLE_OUTPUT_SCRATCH_BYTES;
}

function assertStreamingChildEvidence(
    batchIndex: number,
    outputPages: number,
    report: IScanCleanupRepresentationReport | null,
    stamp: TScanCleanupProvenanceStamp | null,
) {
    // Only an empty child may leave either out: pages without their
    // mappings or provenance would publish unaccounted output.
    if (outputPages > 0 && (report === null || stamp === null)) {
        throw new ScanCleanupContractError(
            `Scan cleanup batch ${String(batchIndex)} produced pages without its representation report or provenance stamp`,
        );
    }
}

async function estimateStreamingBatchScratchBytes(
    pageSizeStore: IPdfPageSizeStore,
    pageNumbers: TScanCleanupPageScope,
    dpiDetails: TScanCleanupDpiDetails,
    preserveOriginalQuality: boolean,
    signal: AbortSignal,
): Promise<number | null> {
    let documentDpi = resolveSourceDpi(dpiDetails.documentDpi);
    let largestBatchBytes: number | null = 0;
    for (const batch of iterateScanCleanupPageBatches(pageNumbers.length, SCAN_CLEANUP_STREAMING_BATCH_PAGES)) {
        signal.throwIfAborted();
        const batchPageNumbers = collectScanCleanupPageScopeBatch(pageNumbers, batch);
        if (batchPageNumbers.length === 0) {
            continue;
        }
        const plans: IScanCleanupRasterHandoffPlan[] = [];
        for (const pageNumber of batchPageNumbers) {
            const page = await pageSizeStore.getPage(pageNumber);
            const guardrail = resolveScanCleanupDocumentGuardrail(undefined, undefined, page);
            if (guardrail === undefined) {
                largestBatchBytes = null;
                break;
            }
            if (dpiDetails.documentDpi !== undefined && dpiDetails.documentDpi !== null) {
                documentDpi = Math.max(documentDpi, resolveSourceDpi(dpiDetails.documentDpi));
            }
            if (preserveOriginalQuality) {
                // Lossless children render their analysis page at no more
                // than DETECTION_DPI. A page without source image metadata
                // still has a bounded geometry raster, so the admission does
                // not silently ignore vector or mixed pages.
                plans.push({ renderDpi: DETECTION_DPI, raster: guardrail });
                continue;
            }
            const { dpi: renderDpi } = resolveScanCleanupPlannedDpi({
                sourceDpi: resolveSourceDpi(undefined, documentDpi),
                // An unresolved Auto page may still synthesize a bilevel layer;
                // using that larger pixel allowance keeps this estimate safe.
                outputCarriesBinaryLayer: true,
                sourceRasterDetected: dpiDetails.detected && dpiDetails.documentDpi !== undefined && dpiDetails.documentDpi !== null,
                maxPixels: resolveScanCleanupPipelineMaxPixels(),
                guardrail,
            });
            plans.push({
                renderDpi,
                raster: guardrail,
                additionalRenderDpis: [DETECTION_DPI],
                renderCopies: 1,
                additionalScratchBytes: estimateNativeOutputScratchBytes(guardrail, renderDpi),
            });
        }
        if (largestBatchBytes === null) {
            continue;
        }
        const batchBytes = plans.length === batchPageNumbers.length ? estimateRawRasterBytes(plans, plans.length) : null;
        largestBatchBytes = batchBytes === null ? null : Math.max(largestBatchBytes, batchBytes);
    }
    return largestBatchBytes;
}

function createStreamingBatchProgressTracker(pageCount: number, emitProgress: TEmitScanCleanupProgress) {
    const completedPageNumbers = new Set<number>();
    let lastRasterizedUnits: number | undefined;
    const advanceRasterized = (units: number) => {
        const clamped = Math.min(pageCount, units);
        lastRasterizedUnits = lastRasterizedUnits === undefined ? clamped : Math.max(lastRasterizedUnits, clamped);
    };
    return {
        forChildBatch(batchStartOffset: number): TEmitScanCleanupProgress {
            return (childStage, childCompletedUnits, _totalUnits, completedPages, progressOptions) => {
                if (
                    completedPages !== undefined &&
                    (childStage === 'rendering' || childStage === 'classifying' || childStage === 'collecting')
                ) {
                    for (const pageNumber of completedPages) {
                        completedPageNumbers.add(pageNumber);
                    }
                }
                const childRasterized = childStage === 'rasterizing' ? childCompletedUnits : progressOptions?.rasterizedUnits;
                if (childRasterized !== undefined) {
                    advanceRasterized(batchStartOffset + childRasterized);
                }
                if (completedPageNumbers.size > 0) {
                    advanceRasterized(completedPageNumbers.size);
                }
                emitProgress('rendering', completedPageNumbers.size, pageCount, completedPageNumbers, {
                    ...(lastRasterizedUnits === undefined ? {} : { rasterizedUnits: lastRasterizedUnits }),
                    ...(progressOptions?.activePageNumbers === undefined ? {} : { activePageNumbers: progressOptions.activePageNumbers }),
                    ...(progressOptions?.activeSubPageStage === undefined
                        ? {}
                        : { activeSubPageStage: progressOptions.activeSubPageStage }),
                });
            };
        },
        completeBatch(batchPageNumbers: readonly number[], endOffsetExclusive: number) {
            for (const pageNumber of batchPageNumbers) {
                completedPageNumbers.add(pageNumber);
            }
            lastRasterizedUnits = Math.max(lastRasterizedUnits ?? 0, Math.min(pageCount, endOffsetExclusive));
            emitProgress('rendering', endOffsetExclusive, pageCount, completedPageNumbers, {
                rasterizedUnits: lastRasterizedUnits,
            });
        },
    };
}

/**
 * Run the final renderer one native window at a time. Each child conversion
 * retains the existing page-plan and assembly behavior, but its explicit page
 * scope is bounded and its output is published into the coordinator scratch
 * directory. The coordinator only keeps the child PDF paths and scalar
 * counters, then qpdf performs one ordered final merge before the atomic
 * handoff at the caller.
 */
async function runStreamingScanCleanupConversion({
    request,
    paths,
    signal,
    policy,
    log,
    dependencies,
    emitProgress,
    pageNumbers,
    pageCount,
    documentPageCount,
    preparedPdfPath,
    stagedPdfPath,
    scratch,
    summary,
    geometrySidecarPath,
    dpiDetails,
    forEachBatch,
    documentCanvas,
    options,
    provenance,
    onRecoveryPending,
    sourceText,
    checkpoint,
    checkpointNativeToolIdentity,
    checkpointRasterIdentity,
    claimRetainedAnalysisRaster,
}: Omit<IScanCleanupBatchExecution, 'pageSizeStore'> & {
    pageCount: number;
    geometrySidecarPath: string;
    forEachBatch: TForEachScanCleanupConversionBatch;
    provenance: IScanCleanupProvenanceInputs;
}) {
    if (documentPageCount <= SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
        throw new ScanCleanupContractError('Streaming scan cleanup requires an xlarge document');
    }
    // The native geometry sidecar was materialized during the parent canvas
    // pass. Children share a sequential cursor and advance it through each
    // batch; a child serves backward reads from geometry it materialized while
    // planning that batch so no consumer reopens the sidecar from page one.
    const pageSizeStore = createPageSizeStoreFromGeometrySidecar(geometrySidecarPath, signal);
    const largestBatchBytes = await estimateStreamingBatchScratchBytes(
        pageSizeStore,
        pageNumbers,
        dpiDetails,
        request.options.preserveOriginalQuality === true,
        signal,
    );
    const scratchAdmission = await resolveScanCleanupScratchAdmission(
        largestBatchBytes,
        resolveCombineOutputByteCap(pageCount),
        scratch,
        dependencies.getAvailableScratchBytes,
    );
    log('debug', 'Scan cleanup run scratch admission ' + JSON.stringify(scratchAdmission));
    if (!scratchAdmission.admitted) {
        await pageSizeStore.close();
        throw new ScanCleanupInsufficientScratchError(scratchAdmission.availableBytes, scratchAdmission.requiredBytes);
    }
    const batchOutputsPath = join(scratch, 'scan-cleanup-batch-outputs.jsonl');
    const batchSummariesPath = join(scratch, 'scan-cleanup-batch-summaries.jsonl');
    const outputMappingsPath = join(scratch, 'scan-cleanup-output-mappings.jsonl');
    const outputPagesPath = join(scratch, 'scan-cleanup-output-pages.jsonl');
    const outputHandle = await open(batchOutputsPath, 'w');
    const summaryHandle = await open(batchSummariesPath, 'w');
    const mappingHandle = await open(outputMappingsPath, 'w');
    const pageHandle = await open(outputPagesPath, 'w');
    const batchProgress = createStreamingBatchProgressTracker(pageCount, emitProgress);
    // The run's own provenance, gathered from each child's stamp with its
    // output ordinals moved past the children before it.
    const runStamp = {
        effectiveOptions: [] as IBuildScanCleanupProvenanceStampInput['effectiveOptions'][number][],
        outputMappings: [] as IScanCleanupOutputMapping[],
        pagePlanDigests: [] as IBuildScanCleanupProvenanceStampInput['pagePlanDigests'][number][],
        backends: null as null | Pick<TScanCleanupProvenanceStamp['buildIds'], 'assemblerBackend' | 'transportMode'>,
        executedScanCleanupDigests: new Set<string>(),
        executedScanCleanupThreadsDigests: new Set<string>(),
    };
    let batchCount = 0;
    let outputBatchCount = 0;
    const streamingChild = { confirmedBlankSources: 0 };
    try {
        await forEachBatch(async (batch) => {
            const { pageNumbers: batchPageNumbers, boundedDetectionFields } = batch;
            const batchOutputPath = join(scratch, `scan-cleanup-batch-${String(batch.batchIndex)}.pdf`);
            const batchGeometry =
                checkpoint === undefined
                    ? null
                    : await Promise.all(batchPageNumbers.map((pageNumber) => pageSizeStore.getPage(pageNumber)));
            let batchRasterFacts: Array<IDetectedPageRaster | null> | null = null;
            if (checkpoint !== undefined) {
                batchRasterFacts = [];
                for (const pageNumber of batchPageNumbers) {
                    signal.throwIfAborted();
                    const raster = await dpiDetails.getPageRaster(pageNumber);
                    dpiDetails.recordPageRaster?.(pageNumber, raster);
                    batchRasterFacts.push(raster ?? null);
                }
            }
            const batchSignature =
                checkpoint === undefined
                    ? null
                    : computeScanCleanupBatchCheckpointSignature({
                          batchIndex: batch.batchIndex,
                          pageNumbers: batchPageNumbers,
                          boundedDetectionFields,
                          nativeToolIdentity: checkpointNativeToolIdentity,
                          rasterIdentity: checkpointRasterIdentity,
                          batchGeometry,
                          batchRasterFacts,
                      });
            const ordinalOffset = summary.outputPages;
            const restoredCandidate =
                checkpoint !== undefined && batchSignature !== null
                    ? await checkpoint.restoreCompletedBatch(batch.batchIndex, batchSignature, batchPageNumbers, batchOutputPath)
                    : null;
            // An empty checkpoint summary counts skipped halves, not sources.
            // Revalidate its page records (the page checkpoints still apply).
            const restoredBatch =
                restoredCandidate !== null &&
                restoredCandidate.hasBatchPdf === restoredCandidate.summary.outputPages > 0 &&
                (restoredCandidate.hasBatchPdf || !request.options.skipBlankPages)
                    ? restoredCandidate
                    : null;
            let childSummary: TScanCleanupSummary;
            let childReport: IScanCleanupRepresentationReport | null;
            let childStamp: TScanCleanupProvenanceStamp | null;
            if (restoredBatch !== null) {
                childSummary = restoredBatch.summary;
                childReport = restoredBatch.representationReport;
                childStamp = restoredBatch.provenanceStamp;
                assertStreamingChildEvidence(batch.batchIndex, childSummary.outputPages, childReport, childStamp);
                sourceText.pages.push(
                    ...restoredBatch.sourceTextPages.map((page) => ({
                        ...page,
                        outputPageIndex: page.outputPageIndex + ordinalOffset,
                    })),
                );
                sourceText.skippedNonAffine.push(...restoredBatch.skippedNonAffine);
                batchProgress.completeBatch(batchPageNumbers, batch.endOffsetExclusive);
                log(
                    'debug',
                    `Scan cleanup resumed bounded output batch ${String(batch.batchIndex)} ` +
                        `(${String(childSummary.outputPages)} output page(s)) from checkpoint`,
                );
            } else {
                const { sourcePageRange: _sourcePageRange, ...requestWithoutPageRange } = withBoundedDetectionFields(
                    request,
                    boundedDetectionFields,
                );
                const childRequest: IRunScanCleanupPipelineRequest = {
                    ...requestWithoutPageRange,
                    outputPdfPath: batchOutputPath,
                    sourcePageNumbers: batchPageNumbers,
                    options,
                    provenance,
                };
                sourceText.outputPageOffset = summary.outputPages;
                const sourceTextPagesBefore = sourceText.pages.length;
                const skippedNonAffineBefore = sourceText.skippedNonAffine.length;
                // Each child owns a scratch directory of its own, so its source
                // and cleaned rasters go once its PDF and evidence are taken,
                // instead of every child's staying until the whole run ends.
                const childScratch = await mkdtemp(join(scratch, `batch-${String(batch.batchIndex)}-`));
                let childRecoveryPending = false;
                childSummary = await executeScanCleanupBatch({
                    request: childRequest,
                    paths,
                    signal,
                    policy,
                    log,
                    dependencies,
                    pageNumbers: batchPageNumbers,
                    documentPageCount,
                    preparedPdfPath,
                    stagedPdfPath: batchOutputPath,
                    scratch: childScratch,
                    streamingChild,
                    summary: createEmptyScanCleanupSummary(batchPageNumbers.length, []),
                    pageSizeStore,
                    dpiDetails: dpiDetails,
                    documentCanvas,
                    options,
                    sourceText,
                    ...(checkpoint === undefined
                        ? {}
                        : {
                              checkpoint,
                              checkpointScopeKey: `batch-${String(batch.batchIndex)}-pages`,
                              ...(checkpointNativeToolIdentity === undefined ? {} : { checkpointNativeToolIdentity }),
                              ...(checkpointRasterIdentity === undefined ? {} : { checkpointRasterIdentity }),
                          }),
                    ...(claimRetainedAnalysisRaster === undefined ? {} : { claimRetainedAnalysisRaster }),
                    onRecoveryPending: (recovery) => {
                        childRecoveryPending = true;
                        return onRecoveryPending(recovery);
                    },
                    emitProgress: batchProgress.forChildBatch(batch.startOffset),
                });
                batchProgress.completeBatch(batchPageNumbers, batch.endOffsetExclusive);
                childReport = await readChildJson(join(childScratch, 'scan-cleanup-representation-report.json'), (value) =>
                    v.parse(CHILD_REPRESENTATION_REPORT_SCHEMA, value),
                );
                childStamp = await readChildJson(
                    join(childScratch, 'scan-cleanup-provenance-stamp.json'),
                    decodeScanCleanupProvenanceStamp,
                );
                assertStreamingChildEvidence(batch.batchIndex, childSummary.outputPages, childReport, childStamp);
                if (checkpoint !== undefined && batchSignature !== null && !childRecoveryPending) {
                    const batchSourceTextPages = sourceText.pages.slice(sourceTextPagesBefore).map((page) => ({
                        ...page,
                        outputPageIndex: page.outputPageIndex - ordinalOffset,
                    }));
                    const batchSkippedNonAffine = sourceText.skippedNonAffine.slice(skippedNonAffineBefore);
                    await checkpoint.commitCompletedBatch({
                        batchIndex: batch.batchIndex,
                        firstPageNumber: batchPageNumbers[0]!,
                        batchSignature,
                        batchPdfPath: childSummary.outputPages > 0 ? batchOutputPath : null,
                        summary: childSummary,
                        representationReport: childReport,
                        provenanceStamp: childStamp,
                        sourceTextPages: batchSourceTextPages,
                        skippedNonAffine: batchSkippedNonAffine,
                    });
                }
                if (!childRecoveryPending) {
                    await rm(childScratch, {
                        recursive: true,
                        force: true,
                    });
                }
            }
            // An empty child, every page excluded or blank, accounts for its
            // pages and contributes no PDF to the merge.
            if (childSummary.outputPages > 0) {
                await appendJsonLine(outputHandle, {
                    path: batchOutputPath,
                    pageCount: childSummary.outputPages,
                });
                outputBatchCount += 1;
            }
            for (const mapping of childReport?.outputMappings ?? []) {
                await appendJsonLine(mappingHandle, offsetOutputOrdinal(mapping, ordinalOffset));
            }
            for (const page of childReport?.pages ?? []) {
                await appendJsonLine(pageHandle, {
                    ...page,
                    outputPageNumber: page.outputPageNumber + ordinalOffset,
                    outputOrdinal: page.outputOrdinal + ordinalOffset,
                });
            }
            if (childStamp !== null) {
                runStamp.effectiveOptions.push(...childStamp.effectiveOptions.perSourcePage);
                runStamp.pagePlanDigests.push(...childStamp.pagePlanDigests);
                runStamp.outputMappings.push(...childStamp.outputMappings.map((mapping) => offsetOutputOrdinal(mapping, ordinalOffset)));
                runStamp.backends ??= {
                    assemblerBackend: childStamp.buildIds.assemblerBackend,
                    transportMode: childStamp.buildIds.transportMode,
                };
                if (childStamp.buildIds.nativeBinarySha256s.scanCleanup !== undefined) {
                    runStamp.executedScanCleanupDigests.add(childStamp.buildIds.nativeBinarySha256s.scanCleanup);
                }
                if (childStamp.buildIds.nativeBinarySha256s.scanCleanupThreads !== undefined) {
                    runStamp.executedScanCleanupThreadsDigests.add(childStamp.buildIds.nativeBinarySha256s.scanCleanupThreads);
                }
            }
            await appendJsonLine(summaryHandle, {
                batchIndex: batch.batchIndex,
                firstPageNumber: batchPageNumbers[0],
                inputPages: childSummary.inputPages,
                outputPages: childSummary.outputPages,
                summary: childSummary,
            });
            batchCount += 1;
            summary.outputPages += childSummary.outputPages;
            summary.spreadsSplit += childSummary.spreadsSplit;
            summary.offcutsDiscarded += childSummary.offcutsDiscarded;
            summary.deskewSkipped += childSummary.deskewSkipped;
            summary.cropSkipped += childSummary.cropSkipped;
            summary.excludedPages += childSummary.excludedPages;
            summary.blankPagesSkipped += childSummary.blankPagesSkipped;
            summary.accessibilityTagsRemoved ||= childSummary.accessibilityTagsRemoved;
            // The caller reads one summary whatever the document size, so a
            // child's conditions reach it as a one-batch run's do.
            summary.warnings.push(...childSummary.warnings);
            summary.warningEvents?.push(...(childSummary.warningEvents ?? []));
            log(
                'debug',
                `Scan cleanup completed bounded output batch ${String(batch.batchIndex)} ` +
                    `(${String(childSummary.outputPages)} output page(s))`,
            );
        });
        await Promise.all([mappingHandle.close(), pageHandle.close()]);
        if (batchCount === 0 || summary.outputPages === 0) {
            const { confirmedBlankSources } = streamingChild;
            if (confirmedBlankSources > 0 && confirmedBlankSources + summary.excludedPages === pageCount) {
                throw new ScanCleanupAllBlankError();
            }
            throw new ScanCleanupContractError('evb-scan-cleanup produced no output pages');
        }
        // One stamp for the whole document, which the final overlay records
        // after the merge: a merged batch PDF keeps neither batch's own.
        const mergedNativeBinarySha256s: Record<string, string> = { ...provenance.nativeBinarySha256s };
        const singleDigest = provenance.nativeBinarySha256s.scanCleanup;
        const observedPrimaryDigests = [...runStamp.executedScanCleanupDigests];
        const observedThreadsDigests = [...runStamp.executedScanCleanupThreadsDigests];
        if (observedPrimaryDigests.length === 1 && observedThreadsDigests.length === 0) {
            mergedNativeBinarySha256s.scanCleanup = observedPrimaryDigests[0]!;
        } else if (observedPrimaryDigests.length > 0 || observedThreadsDigests.length > 0) {
            const threadsCandidate = observedThreadsDigests[0] ?? observedPrimaryDigests.find((digest) => digest !== singleDigest);
            if (singleDigest !== undefined && observedPrimaryDigests.includes(singleDigest)) {
                mergedNativeBinarySha256s.scanCleanup = singleDigest;
            } else if (observedPrimaryDigests[0] !== undefined) {
                mergedNativeBinarySha256s.scanCleanup = observedPrimaryDigests[0];
            }
            if (threadsCandidate !== undefined && threadsCandidate !== mergedNativeBinarySha256s.scanCleanup) {
                mergedNativeBinarySha256s.scanCleanupThreads = threadsCandidate;
            }
        }
        const stamp = buildScanCleanupProvenanceStamp({
            sourceSha256: provenance.sourceSha256,
            effectiveOptions: runStamp.effectiveOptions,
            outputMappings: runStamp.outputMappings,
            pagePlanDigests: runStamp.pagePlanDigests,
            buildIds: await buildScanCleanupStampBuildIds({
                paths,
                assemblerBackend:
                    runStamp.backends?.assemblerBackend ??
                    (isHostWasmPdfImageCombinePath(paths.pdfImageCombineBinary)
                        ? 'host-wasm-pdf-image-combine'
                        : 'native-pdf-image-combine'),
                transportMode: runStamp.backends?.transportMode ?? 'file-ppm',
                ...(dependencies.hashNativeBinary === undefined ? {} : { hashNativeBinary: dependencies.hashNativeBinary }),
                reusableNativeBinarySha256s: mergedNativeBinarySha256s,
            }),
        });
        await writeFile(join(scratch, 'scan-cleanup-provenance-stamp.json'), `${JSON.stringify(stamp, null, 2)}\n`);
        sourceText.provenanceStampHex = encodeScanCleanupProvenanceStampHex(stamp);
        await validateScanCleanupBatchSummarySidecar(batchSummariesPath, batchCount, signal, pageNumbers);
        emitProgress('assembling', 0, summary.outputPages, []);
        await mergeScanCleanupPdfPathSidecar({
            inputPath: batchOutputsPath,
            inputCount: outputBatchCount,
            scratch,
            stagedPdfPath,
            qpdfBinary: paths.qpdfBinary,
            signal,
            log,
            runQpdf: dependencies.runQpdf,
        });
        // The aggregate completion count is authoritative for this final
        // event. Do not attach an empty page list, which the progress schema
        // correctly rejects as inconsistent with completedUnits.
        emitProgress('assembling', summary.outputPages, summary.outputPages);
        const [sourceFile, outputFile] = await Promise.all([stat(preparedPdfPath), stat(stagedPdfPath)]);
        if (outputFile.size <= 0) {
            throw new ScanCleanupContractError('PDF assembler produced an empty file');
        }
        const fullDocumentRun = request.sourcePageNumbers === undefined && request.sourcePageRange === undefined;
        if (fullDocumentRun && request.options.outputMode === 'auto' && dpiDetails.compactLayeredPageCountComplete !== true) {
            throw new ScanCleanupStreamingEvidenceError(
                batchSummariesPath,
                'Automatic scan cleanup could not establish a bounded compact-source budget for the full xlarge document; ' +
                    'source raster probing was incomplete, so publication was refused',
            );
        }
        const compactSourceBudget = resolveScanCleanupCompactSourceBudget({
            documentPageCount,
            options: request.options,
            partialRun: !fullDocumentRun,
            sourceBytes: sourceFile.size,
            ...(dpiDetails.compactLayeredPageCount === undefined ? {} : { compactLayeredPageCount: dpiDetails.compactLayeredPageCount }),
        });
        // Mappings and page records stream to their own sidecars, one record a
        // line. The top-level report remains a small descriptor, so diagnostics
        // can read them without a whole-document parse.
        const representationReport: IScanCleanupRepresentationReport = {
            schemaVersion: 1,
            sourceBytes: sourceFile.size,
            outputBytes: outputFile.size,
            outputToSourceByteRatio: outputFile.size / sourceFile.size,
            compactSourceBudget,
            outputMappings: [],
            pages: [],
            outputMappingsSidecarPath: outputMappingsPath,
            pagesSidecarPath: outputPagesPath,
        };
        const representationReportPath = join(scratch, 'scan-cleanup-representation-report.json');
        await writeFile(representationReportPath, `${JSON.stringify(representationReport, null, 2)}\n`);
        await validateScanCleanupStreamingReport(representationReportPath, batchSummariesPath, batchCount, signal, pageNumbers);
        try {
            assertScanCleanupCompactSourceBudget(outputFile.size, compactSourceBudget);
        } catch (error) {
            throw new ScanCleanupStreamingEvidenceError(batchSummariesPath, getErrorMessage(error));
        }
        return summary;
    } finally {
        await Promise.all([
            outputHandle.close(),
            summaryHandle.close(),
            mappingHandle.close().catch(() => undefined),
            pageHandle.close().catch(() => undefined),
            pageSizeStore.close(),
        ]);
    }
}

const SAME_VOLUME_HARDLINK_UNSUPPORTED_CODES = new Set(['EPERM', 'ENOTSUP', 'EOPNOTSUPP', 'ENOSYS', 'EMLINK', 'EACCES']);

export interface IScanCleanupFinalHandoffFileSystem {
    link?: typeof link;
    copyFile?: typeof copyFile;
    rename?: typeof rename;
    rm?: typeof rm;
    stat?: typeof stat;
}

export interface IScanCleanupFinalHandoffOptions {
    /**
     * Allow same-volume zero-copy hard-link/rename handoff from scratch.
     * Defaults to `false` so user-selected output paths keep destination-local
     * copy+rename and preserve setgid/ACL/permission inheritance.
     */
    allowSameVolumeHandoff?: boolean;
    fileSystem?: IScanCleanupFinalHandoffFileSystem;
}

/**
 * Publishes the validated staged PDF to `outputPdfPath`:
 * 1. For user-selected paths (`allowSameVolumeHandoff !== true`) or POSIX setgid
 *    destination directories (`mode & 0o2000`), uses destination-local
 *    `copyFile(stagedPdfPath, publishTempPath)` + atomic `rename(publishTempPath, outputPdfPath)`
 *    so destination-directory GID/ACL/permission inheritance is preserved.
 * 2. When `allowSameVolumeHandoff === true` (app-owned generated outputs), attempts
 *    a same-volume zero-copy stage via `link(stagedPdfPath, publishTempPath)`
 *    followed by atomic `rename(publishTempPath, outputPdfPath)`, keeping
 *    `stagedPdfPath` intact in scratch if abort or destination replacement fails.
 * 3. When the filesystem does not support hard links, tries direct atomic
 *    `rename(stagedPdfPath, outputPdfPath)` (preserving `stagedPdfPath` on failure).
 * 4. Falls back on `EXDEV` (cross-volume) to `copyFile(stagedPdfPath, publishTempPath)`
 *    + `rename(publishTempPath, outputPdfPath)`.
 */
export async function publishValidatedScanCleanupPdf(
    stagedPdfPath: string,
    publishTempPath: string,
    outputPdfPath: string,
    signal: AbortSignal,
    options?: IScanCleanupFinalHandoffOptions,
): Promise<'same-volume-link' | 'same-volume-rename' | 'cross-volume-copy'> {
    const fileSystem = options?.fileSystem;
    const linkFn = fileSystem?.link ?? link;
    const copyFileFn = fileSystem?.copyFile ?? copyFile;
    const renameFn = fileSystem?.rename ?? rename;
    const rmFn = fileSystem?.rm ?? rm;
    const statFn = fileSystem?.stat ?? stat;

    if (signal.aborted) {
        throw signal.reason;
    }

    const cleanupPublishTemp = async () => {
        await rmFn(publishTempPath, { force: true }).catch(() => undefined);
    };

    const crossVolumeCopyAndRename = async () => {
        try {
            await copyFileFn(stagedPdfPath, publishTempPath);
            if (signal.aborted) {
                await cleanupPublishTemp();
                throw signal.reason;
            }
            await renameFn(publishTempPath, outputPdfPath);
            return 'cross-volume-copy' as const;
        } catch (error) {
            await cleanupPublishTemp();
            throw error;
        }
    };

    if (options?.allowSameVolumeHandoff !== true) {
        return await crossVolumeCopyAndRename();
    }

    if (process.platform !== 'win32') {
        try {
            const destDirStat = await statFn(dirname(outputPdfPath));
            if ((destDirStat.mode & 0o2000) !== 0) {
                return await crossVolumeCopyAndRename();
            }
        } catch {
            return await crossVolumeCopyAndRename();
        }
    }

    try {
        await linkFn(stagedPdfPath, publishTempPath);
    } catch (linkError) {
        const code = isErrnoException(linkError) ? linkError.code : undefined;
        if (code === 'EXDEV') {
            return await crossVolumeCopyAndRename();
        }
        if (typeof code === 'string' && SAME_VOLUME_HARDLINK_UNSUPPORTED_CODES.has(code)) {
            if (signal.aborted) {
                throw signal.reason;
            }
            try {
                await renameFn(stagedPdfPath, outputPdfPath);
                return 'same-volume-rename';
            } catch (renameError) {
                const renameCode = isErrnoException(renameError) ? renameError.code : undefined;
                if (renameCode === 'EXDEV') {
                    return await crossVolumeCopyAndRename();
                }
                throw renameError;
            }
        }
        throw linkError;
    }

    try {
        if (signal.aborted) {
            await cleanupPublishTemp();
            throw signal.reason;
        }
        await renameFn(publishTempPath, outputPdfPath);
        return 'same-volume-link';
    } catch (error) {
        await cleanupPublishTemp();
        throw error;
    }
}

export async function runScanCleanupConversion(
    request: IRunScanCleanupPipelineRequest,
    paths: IScanCleanupWorkerPaths,
    signal: AbortSignal,
    onProgress: (progress: TScanCleanupProgress) => void,
    policy: IScanCleanupRuntimePolicy,
    log: TScanCleanupLog = () => undefined,
    dependencies: IRunScanCleanupPipelineDependencies & {
        claimRetainedAnalysisRaster?: TScanCleanupClaimRetainedAnalysisRaster | undefined;
    },
): Promise<TScanCleanupSummary> {
    const ownsScratch = paths.scratchDir === undefined;
    const scratch = paths.scratchDir ?? (await createScanCleanupScratchDir(paths.tempDir));
    const claimRetainedAnalysisRaster =
        dependencies.claimRetainedAnalysisRaster ??
        (paths.scratchDir === undefined ? undefined : retainedAnalysisRasterClaimersByScratchDir.get(paths.scratchDir));
    const sessionId = randomUUID();
    const stagedPdfPath = join(scratch, 'cleaned.pdf');
    const publishTempPath = join(dirname(request.outputPdfPath), `.${sessionId}.scan-cleanup.tmp`);
    let preserveScratchForDiagnostics = false;
    let pendingSidecarRecovery: Promise<boolean> | null = null;
    let scratchCleanupPromise: Promise<void> | null = null;
    let pageSizeStore: IPdfPageSizeStore | null = null;
    let checkpoint: IScanCleanupConversionCheckpoint | null = null;
    let geometrySidecarPath: string | null = null;
    const cleanupScratch = () => {
        if (!ownsScratch) {
            return Promise.resolve();
        }
        scratchCleanupPromise ??= (pendingSidecarRecovery ?? Promise.resolve(true))
            .then(async (proven) => {
                if (!proven) {
                    log('warn', `Retaining scan cleanup recovery scratch until producer termination and recovery are proven: ${scratch}`);
                    return;
                }
                await rm(scratch, {
                    recursive: true,
                    force: true,
                });
            })
            .catch((error) => {
                log('warn', `Failed to cleanup scan cleanup recovery scratch: ${getErrorMessage(error)}`);
            });
        return pendingSidecarRecovery === null ? scratchCleanupPromise : Promise.resolve();
    };
    const retainScratchUntilRecovery = (recovery: Promise<boolean>) => {
        const observed = recovery.catch((error) => {
            log('warn', `Scan cleanup recovery did not complete: ${getErrorMessage(error)}`);
            return false;
        });
        pendingSidecarRecovery =
            pendingSidecarRecovery === null
                ? observed
                : Promise.all([pendingSidecarRecovery, observed]).then((proofs) => proofs.every(Boolean));
        return observed.then(() => scratchCleanupPromise).then(() => undefined);
    };

    return coordinateScanCleanupConversion<
        TScanCleanupSummary,
        {
            sourceText: IScanCleanupSourceTextSink;
            stagedPdfValidated: boolean;
        },
        IPdfPageSizeStore,
        TScanCleanupDpiDetails,
        { pdfPath: string }
    >({
        request,
        signal,
        onProgress,
        log,
        host: {
            async prepareSource({ request: inputRequest, signal: opSignal }) {
                // Keep qpdf repair in the import/open boundary; this pipeline consumes
                // the validated source directly.
                const pdfPath = inputRequest.sourcePdfPath;
                const documentPageCount = await dependencies.getPageCount(pdfPath, { signal: opSignal });
                return {
                    documentPageCount,
                    preparedWarnings: [],
                    prepared: { pdfPath },
                };
            },
            async openGeometryAndProbe({
                inputRequest,
                smallStoreFields,
                documentPageCount,
                pageNumbers,
                largeStreamingRun,
                emitProgress,
                prepared,
                signal: opSignal,
            }) {
                const pdfPageOpsBinary = paths.pdfPageOpsBinary;
                if (!pdfPageOpsBinary) {
                    throw new ScanCleanupNativeToolUnavailableError('evb-pdf-page-ops');
                }
                const suppliedMetadata =
                    inputRequest.detectionResultStore === undefined
                        ? inputRequest.sourcePageMetadataByPage
                        : smallStoreFields?.sourcePageMetadataByPage;
                let suppliedMetadataComplete = suppliedMetadata !== undefined;
                if (suppliedMetadataComplete) {
                    for (let pageNumber = 1; pageNumber <= documentPageCount; pageNumber += 1) {
                        if (suppliedMetadata?.[String(pageNumber)] === undefined) {
                            suppliedMetadataComplete = false;
                            break;
                        }
                    }
                }
                const pageSizeOptions = {
                    pdfPageOpsBinary,
                    qpdfBinary: paths.qpdfBinary,
                    log,
                    runPageOps: dependencies.runPageOps,
                    signal: opSignal,
                    tempDir: scratch,
                };
                try {
                    if (suppliedMetadataComplete && suppliedMetadata !== undefined) {
                        if (largeStreamingRun) {
                            throw new Error('Scan cleanup xlarge conversion requires a bounded page-size store, not a metadata map');
                        }
                        pageSizeStore = createPageSizeStoreFromMetadata(suppliedMetadata, documentPageCount);
                    } else {
                        pageSizeStore = await dependencies.getPageSizeStore(prepared.pdfPath, pageSizeOptions);
                    }
                    const openedPageSizeStore = pageSizeStore;
                    await openedPageSizeStore.getPage(1);
                    if (openedPageSizeStore.pageCount !== documentPageCount) {
                        throw new Error(
                            `Scan cleanup received geometry for ${String(openedPageSizeStore.pageCount ?? 0)} of ${String(documentPageCount)} pages`,
                        );
                    }
                } catch (error) {
                    if (opSignal.aborted) {
                        throw error;
                    }
                    throw new Error(`Scan cleanup cannot safely rasterize without trusted page geometry (${getErrorMessage(error)})`, {
                        cause: error,
                    });
                }
                const openedPageSizeStore = pageSizeStore;
                const probesWholeDocument =
                    inputRequest.options.matchPageSize ||
                    (inputRequest.sourcePageNumbers === undefined && inputRequest.sourcePageRange === undefined);
                const dpiProbePages = probesWholeDocument
                    ? undefined
                    : pageNumbers.length <= SCAN_CLEANUP_STREAMING_BATCH_PAGES
                      ? collectScanCleanupPageScopeBatch(pageNumbers, {
                            batchIndex: 0,
                            startOffset: 0,
                            endOffsetExclusive: pageNumbers.length,
                        })
                      : undefined;
                const dpiProbePageCount = dpiProbePages === undefined ? documentPageCount : pageNumbers.length;
                emitProgress('probing', 0, dpiProbePageCount, []);
                const i1PageOpsBinary =
                    !isScanCleanupCliFallbackSentinel(pdfPageOpsBinary) && pdfPageOpsBinary.toLowerCase().endsWith('.wasm')
                        ? pdfPageOpsBinary
                        : undefined;
                const hasRasterProbe = i1PageOpsBinary !== undefined;
                const metadataDpiDetails = largeStreamingRun
                    ? null
                    : await createPageGeometryRasterSource(openedPageSizeStore, documentPageCount, opSignal);
                const structuralDpiDetails: TScanCleanupDpiDetails = largeStreamingRun
                    ? createScanCleanupPageRasterSource({
                          pdfPath: prepared.pdfPath,
                          ...(i1PageOpsBinary === undefined ? {} : { pdfPageOpsBinary: i1PageOpsBinary }),
                          detectSourceDpi: dependencies.detectSourceDpi,
                          log,
                          signal: opSignal,
                          documentPageCount,
                      })
                    : metadataDpiDetails !== null && !hasRasterProbe
                      ? createEmptyPageRasterSource({ compactLayeredPageCountComplete: false })
                      : await dependencies.detectSourceDpi(
                            prepared.pdfPath,
                            log,
                            opSignal,
                            Array.isArray(dpiProbePages) ? dpiProbePages : undefined,
                            (completedPages, totalPages) => emitProgress('probing', completedPages, totalPages),
                            undefined,
                            i1PageOpsBinary === undefined ? undefined : { pdfPageOpsBinary: i1PageOpsBinary },
                        );
                const nonUnitUserUnitByPage = new Map<number, number>();
                if (!largeStreamingRun && structuralDpiDetails.detected) {
                    await openedPageSizeStore.forEachChunk((chunk) => {
                        opSignal.throwIfAborted();
                        for (const page of chunk.pages) {
                            const unit = normalizeScanCleanupUserUnit(page.userUnit);
                            if (unit !== 1) {
                                nonUnitUserUnitByPage.set(page.pageNumber, unit);
                            }
                        }
                    });
                }
                let physicalStructuralDpiDetails = structuralDpiDetails;
                if (largeStreamingRun) {
                    physicalStructuralDpiDetails = withPhysicalPageRasterSource(structuralDpiDetails, nonUnitUserUnitByPage, {
                        live: true,
                    });
                } else if (structuralDpiDetails.detected && nonUnitUserUnitByPage.size > 0) {
                    let maxPhysicalDpi = 0;
                    const scannedPages = Array.isArray(dpiProbePages)
                        ? dpiProbePages
                        : Array.from({ length: documentPageCount }, (_, index) => index + 1);
                    for (const pageNumber of scannedPages) {
                        const raster = scaleDetectedPageRasterForUserUnit(
                            await structuralDpiDetails.getPageRaster(pageNumber),
                            nonUnitUserUnitByPage.get(pageNumber),
                        );
                        if (raster !== undefined && Number.isFinite(raster.dpi) && raster.dpi > 0) {
                            maxPhysicalDpi = Math.max(maxPhysicalDpi, raster.dpi);
                        }
                    }
                    physicalStructuralDpiDetails = withPhysicalPageRasterSource(structuralDpiDetails, nonUnitUserUnitByPage, {
                        documentDpiOverride: maxPhysicalDpi > 0 ? maxPhysicalDpi : structuralDpiDetails.documentDpi,
                    });
                }
                const structuralCompactCountComplete = physicalStructuralDpiDetails.compactLayeredPageCountComplete === true;
                const dpiDetails = physicalStructuralDpiDetails.detected
                    ? physicalStructuralDpiDetails
                    : metadataDpiDetails !== null
                      ? {
                            ...metadataDpiDetails,
                            compactLayeredPageCountComplete: structuralCompactCountComplete,
                            ...(structuralCompactCountComplete && physicalStructuralDpiDetails.compactLayeredPageCount !== undefined
                                ? { compactLayeredPageCount: physicalStructuralDpiDetails.compactLayeredPageCount }
                                : {}),
                        }
                      : physicalStructuralDpiDetails;
                if (metadataDpiDetails && !physicalStructuralDpiDetails.detected) {
                    emitProgress('probing', dpiProbePageCount, dpiProbePageCount, dpiProbePages);
                }
                const fullDocumentRun = inputRequest.sourcePageNumbers === undefined && inputRequest.sourcePageRange === undefined;
                if (
                    !largeStreamingRun &&
                    fullDocumentRun &&
                    inputRequest.options.outputMode === 'auto' &&
                    dpiDetails.compactLayeredPageCountComplete === false
                ) {
                    throw new ScanCleanupStreamingEvidenceError(
                        join(scratch, 'scan-cleanup-representation-report.json'),
                        'Automatic scan cleanup could not establish a bounded compact-source budget for the full document; ' +
                            'source raster probing was incomplete, so publication was refused',
                    );
                }
                geometrySidecarPath = largeStreamingRun ? join(scratch, 'scan-cleanup-page-geometry.jsonl') : null;
                const geometrySidecarHandle = geometrySidecarPath === null ? null : await open(geometrySidecarPath, 'w');
                if (geometrySidecarHandle !== null) {
                    try {
                        await appendJsonLine(geometrySidecarHandle, {
                            format: PAGE_GEOMETRY_SIDECAR_FORMAT,
                            schemaVersion: PAGE_GEOMETRY_SIDECAR_SCHEMA_VERSION,
                            pageCount: documentPageCount,
                        });
                    } catch (error) {
                        await geometrySidecarHandle.close().catch(() => undefined);
                        throw error;
                    }
                }
                return {
                    pageSizeStore: openedPageSizeStore,
                    rasterSource: dpiDetails,
                    rasterMaxPixels: policy.rasterMaxPixels,
                    ...(geometrySidecarHandle === null
                        ? {}
                        : {
                              onGeometryPage: (page) => {
                                  const unit = normalizeScanCleanupUserUnit(page.userUnit);
                                  if (unit !== 1) {
                                      nonUnitUserUnitByPage.set(page.pageNumber, unit);
                                  }
                                  return appendJsonLine(geometrySidecarHandle, page);
                              },
                              afterQualityPlan: () => geometrySidecarHandle.close(),
                          }),
                };
            },
            async executeConversion(context) {
                const {
                    inputRequest,
                    request: materializedRequest,
                    documentPageCount,
                    pageNumbers,
                    pageCount,
                    largeStreamingRun,
                    summary,
                    emitProgress,
                    prepared,
                    pageSizeStore: geometryPageSizeStore,
                    rasterSource: dpiDetails,
                    qualityPlan,
                    signal: opSignal,
                } = context;
                const { documentCanvas, options } = qualityPlan;
                let cachedSourceSha256 = inputRequest.provenance?.sourceSha256;
                let checkpointNativeToolIdentity: Record<string, string> | undefined;
                let checkpointRasterIdentity: IScanCleanupRasterProducerIdentity | null | undefined;
                if (paths.checkpointDir !== undefined) {
                    opSignal.throwIfAborted();
                    const verifiedSourceSha256 = await sha256ScanCleanupFile(prepared.pdfPath);
                    cachedSourceSha256 ??= verifiedSourceSha256;
                    checkpointRasterIdentity =
                        dependencies.resolveRasterProducerIdentity !== undefined
                            ? await dependencies.resolveRasterProducerIdentity()
                            : undefined;
                    const resolvedToolIdentity = await resolveScanCleanupCheckpointNativeToolIdentity(
                        paths,
                        dependencies.hashNativeBinary,
                        checkpointRasterIdentity,
                    );
                    if (resolvedToolIdentity === null) {
                        log('debug', 'Disabling scan cleanup checkpoint reuse because native tool build identity could not be hashed');
                    } else {
                        checkpointNativeToolIdentity = resolvedToolIdentity;
                        const witness = buildScanCleanupCheckpointWitness({
                            sourceSha256: verifiedSourceSha256,
                            sourceRevision: materializedRequest.sourceRevision ?? null,
                            request: materializedRequest,
                            resolvedOptions: options,
                            pageScope: pageNumbers,
                            documentPageCount,
                            documentCanvas,
                            losslessRun: options.preserveOriginalQuality,
                            rasterMaxPixels: policy.rasterMaxPixels,
                            nativeToolIdentity: checkpointNativeToolIdentity,
                            rasterIdentity: checkpointRasterIdentity,
                            assemblyBackend: inputRequest.assemblyBackend ?? paths.assemblyBackend ?? null,
                            transportMode: inputRequest.transportMode ?? paths.transportMode ?? null,
                            provenanceStampSupport: paths.provenanceStampSupport ?? null,
                        });
                        checkpoint = await openScanCleanupConversionCheckpoint({
                            checkpointDir: paths.checkpointDir,
                            sourcePdfPath: prepared.pdfPath,
                            witness,
                            documentPageCount,
                            mode: largeStreamingRun ? 'streaming' : 'batch',
                            log,
                            ...(paths.checkpointOwnerId === undefined ? {} : { ownerId: paths.checkpointOwnerId }),
                        });
                    }
                }
                const sourceText: IScanCleanupSourceTextSink = {
                    outputPageOffset: 0,
                    pages: [],
                    skippedNonAffine: [],
                };
                if (largeStreamingRun) {
                    if (geometrySidecarPath === null) {
                        throw new Error('Scan cleanup streaming run has no geometry sidecar');
                    }
                    const provenance =
                        inputRequest.provenance ??
                        ({
                            sourceSha256: cachedSourceSha256 ?? (await sha256ScanCleanupFile(prepared.pdfPath)),
                            nativeBinarySha256s: await hashScanCleanupNativeBinarySha256s({
                                paths,
                                ...(dependencies.hashNativeBinary === undefined ? {} : { hashNativeBinary: dependencies.hashNativeBinary }),
                            }),
                        } satisfies IScanCleanupProvenanceInputs);
                    await runStreamingScanCleanupConversion({
                        request: inputRequest,
                        paths,
                        signal: opSignal,
                        policy,
                        log,
                        dependencies,
                        emitProgress,
                        pageNumbers,
                        pageCount,
                        documentPageCount,
                        preparedPdfPath: prepared.pdfPath,
                        stagedPdfPath,
                        scratch,
                        summary,
                        geometrySidecarPath,
                        dpiDetails,
                        forEachBatch: context.forEachBatch,
                        documentCanvas,
                        options,
                        provenance,
                        sourceText,
                        ...(checkpoint === null
                            ? {}
                            : {
                                  checkpoint,
                                  ...(checkpointNativeToolIdentity === undefined ? {} : { checkpointNativeToolIdentity }),
                                  ...(checkpointRasterIdentity === undefined ? {} : { checkpointRasterIdentity }),
                              }),
                        ...(claimRetainedAnalysisRaster === undefined ? {} : { claimRetainedAnalysisRaster }),
                        onRecoveryPending: retainScratchUntilRecovery,
                    });
                } else {
                    await executeScanCleanupBatch({
                        request:
                            cachedSourceSha256 === undefined || materializedRequest.provenance !== undefined
                                ? materializedRequest
                                : {
                                      ...materializedRequest,
                                      provenance: {
                                          sourceSha256: cachedSourceSha256,
                                          nativeBinarySha256s: {},
                                      },
                                  },
                        paths,
                        signal: opSignal,
                        policy,
                        log,
                        dependencies,
                        emitProgress,
                        pageNumbers,
                        documentPageCount,
                        preparedPdfPath: prepared.pdfPath,
                        stagedPdfPath,
                        scratch,
                        summary,
                        pageSizeStore: geometryPageSizeStore,
                        dpiDetails,
                        documentCanvas,
                        options,
                        sourceText,
                        ...(checkpoint === null
                            ? {}
                            : {
                                  checkpoint,
                                  ...(checkpointNativeToolIdentity === undefined ? {} : { checkpointNativeToolIdentity }),
                                  ...(checkpointRasterIdentity === undefined ? {} : { checkpointRasterIdentity }),
                              }),
                        ...(claimRetainedAnalysisRaster === undefined ? {} : { claimRetainedAnalysisRaster }),
                        onRecoveryPending: retainScratchUntilRecovery,
                    });
                }
                return {
                    sourceText,
                    // Single-batch execution validates `stagedPdfPath` before
                    // returning; streaming merges batch PDFs without running a
                    // check on the merged file yet, so `validateAndPublish`
                    // must still validate it.
                    stagedPdfValidated: !largeStreamingRun,
                };
            },
            async validateAndPublish(context, { sourceText, stagedPdfValidated }) {
                const { inputRequest, pageNumbers, pageCount, summary, emitProgress, prepared, signal: opSignal } = context;
                // One overlay over the merged output: a link may name another batch's page.
                const overlaid = await overlayScanCleanupTextLayerAndMeasure(
                    sourceText,
                    paths,
                    prepared.pdfPath,
                    stagedPdfPath,
                    scratch,
                    opSignal,
                    log,
                    dependencies,
                    retainScratchUntilRecovery,
                    sourceText.provenanceStampHex,
                );
                summary.sourceTextOmission = await inspectSkippedScanCleanupSourceText({
                    pages: overlaid.omittedSourcePages,
                    pdfPath: prepared.pdfPath,
                    pdfPageOpsBinary: paths.pdfPageOpsBinary!,
                    signal: opSignal,
                    runPageOps: dependencies.runPageOps,
                });
                summary.accessibilityTagsRemoved ||= overlaid.accessibilityTagsRemoved;
                if (!stagedPdfValidated || overlaid.stagedPdfModified) {
                    await validateStagedPdf(paths.qpdfBinary, stagedPdfPath, opSignal, log, dependencies.runQpdf);
                }
                emitProgress('handoff', 0, pageCount, []);
                await publishValidatedScanCleanupPdf(stagedPdfPath, publishTempPath, inputRequest.outputPdfPath, opSignal, {
                    allowSameVolumeHandoff: paths.allowSameVolumeOutputHandoff === true,
                });
                if (checkpoint !== null) {
                    if (paths.deferCheckpointCleanup === true) {
                        dependencies.onCheckpointReadyForCleanup?.(checkpoint.entryDir);
                        await checkpoint.close().catch((error) => {
                            log('warn', `Failed to release scan cleanup checkpoint lease: ${getErrorMessage(error)}`);
                        });
                    } else {
                        await checkpoint.complete().catch((error) => {
                            log('warn', `Failed to remove completed scan cleanup checkpoint: ${getErrorMessage(error)}`);
                        });
                    }
                    checkpoint = null;
                }
                emitProgress('handoff', pageCount, pageCount, pageNumbers);
                return summary;
            },
            onError(error) {
                if (error instanceof ScanCleanupPdfValidationError || error instanceof ScanCleanupStreamingEvidenceError) {
                    preserveScratchForDiagnostics = true;
                }
            },
            async cleanup() {
                if (checkpoint !== null) {
                    await checkpoint.cleanupTempFiles().catch((error) => {
                        log('warn', `Failed to cleanup scan cleanup checkpoint temp files: ${getErrorMessage(error)}`);
                    });
                    await checkpoint.close().catch((error) => {
                        log('warn', `Failed to release scan cleanup checkpoint lease: ${getErrorMessage(error)}`);
                    });
                }
                if (pageSizeStore !== null) {
                    await pageSizeStore.close().catch((error) => {
                        log('warn', `Failed to close scan cleanup page-size store: ${getErrorMessage(error)}`);
                    });
                }
                await rm(publishTempPath, { force: true }).catch(() => undefined);
                await preserveScanCleanupJsonEvidence(
                    scratch,
                    log,
                    dependencies.evidenceDirectory,
                    undefined,
                    dependencies.evidenceFileFilter,
                ).catch((error) => {
                    log('warn', `Failed to preserve scan cleanup JSON evidence: ${getErrorMessage(error)}`);
                });
                if (preserveScratchForDiagnostics) {
                    log('warn', `Preserving invalid staged scan cleanup PDF for diagnostics: ${stagedPdfPath}`);
                } else {
                    await cleanupScratch();
                }
            },
        },
    });
}

interface IScanCleanupBatchExecution {
    request: IRunScanCleanupPipelineRequest;
    paths: IScanCleanupWorkerPaths;
    signal: AbortSignal;
    policy: IScanCleanupRuntimePolicy;
    log: TScanCleanupLog;
    dependencies: IRunScanCleanupPipelineDependencies;
    emitProgress: TEmitScanCleanupProgress;
    pageNumbers: TScanCleanupPageScope;
    documentPageCount: number;
    preparedPdfPath: string;
    stagedPdfPath: string;
    scratch: string;
    summary: TScanCleanupSummary;
    pageSizeStore: IPdfPageSizeStore;
    dpiDetails: TScanCleanupDpiDetails;
    documentCanvas: TScanCleanupDocumentCanvas | null;
    options: IRunScanCleanupPipelineRequest['options'];
    onRecoveryPending: (recovery: Promise<boolean>) => Promise<void>;
    sourceText: IScanCleanupSourceTextSink;
    /**
     * One batch of a multi-batch run: it may produce no pages, as long as the
     * run produces some, and its navigation is rebuilt by the run's overlay.
     */
    streamingChild?: { confirmedBlankSources: number };
    checkpoint?: IScanCleanupConversionCheckpoint;
    checkpointScopeKey?: string;
    checkpointNativeToolIdentity?: Readonly<Record<string, string>>;
    checkpointRasterIdentity?: IScanCleanupRasterProducerIdentity | null | undefined;
    claimRetainedAnalysisRaster?: TScanCleanupClaimRetainedAnalysisRaster | undefined;
}

async function collectExistingPageCheckpointArtifacts(page: INativeScanCleanupPageV3): Promise<IScanCleanupPageArtifactInput[]> {
    const candidatePaths = new Set<string>([page.pageMetadataPath]);
    for (const output of page.outputs) {
        candidatePaths.add(output.metadataPath);
        candidatePaths.add(output.outputPath);
        if (typeof output.bilevelOutputPath === 'string') {
            candidatePaths.add(output.bilevelOutputPath);
        }
        if (typeof output.backgroundOutputPath === 'string') {
            candidatePaths.add(output.backgroundOutputPath);
        }
        if (typeof output.foregroundMaskOutputPath === 'string') {
            candidatePaths.add(output.foregroundMaskOutputPath);
        }
        if (typeof output.foregroundAlphaOutputPath === 'string') {
            candidatePaths.add(output.foregroundAlphaOutputPath);
        }
    }
    const artifacts: IScanCleanupPageArtifactInput[] = [];
    for (const candidatePath of candidatePaths) {
        try {
            const fileStat = await stat(candidatePath);
            if (fileStat.isFile()) {
                artifacts.push({
                    scratchPath: candidatePath,
                    fileName: basename(candidatePath),
                });
            }
        } catch (error) {
            if (!isErrnoException(error) || error.code !== 'ENOENT') {
                throw error;
            }
        }
    }
    return artifacts;
}

async function collectRenderedCleanupOutputs(
    batch: Pick<IScanCleanupBatchExecution, 'request' | 'paths' | 'scratch' | 'summary' | 'emitProgress' | 'pageNumbers'>,
    plan: Pick<
        Awaited<ReturnType<typeof planScanCleanupFinalPages>>,
        'documentDpi' | 'pageGeometryByNumber' | 'detectedRasterByPage' | 'resolvePageOutputMode'
    >,
    allManifestPages: readonly INativeScanCleanupPageV3[],
    pageDpi: ReadonlyMap<number, number>,
    requirePublishedRaster: NonNullable<IRunScanCleanupPipelineDependencies['requirePublishedRaster']>,
    warn: (message: string) => void,
) {
    const { request, paths, scratch, summary, emitProgress, pageNumbers } = batch;
    const pageCount = pageNumbers.length;
    const outputPages: IRenderedCleanupOutputPage[] = [];
    const pageMetadataBySource = new Map<number, INativeScanCleanupPageMetadataV3>();
    const pages = createScanCleanupRenderedPageReducer(summary, warn);
    const collectedPageNumbers = new Set<number>();
    emitProgress('collecting', 0, pageCount, collectedPageNumbers);
    for (const [pageIndex, page] of allManifestPages.entries()) {
        const pageMetadata = decodeNativeScanCleanupPageMetadataJson(await readFile(page.pageMetadataPath, 'utf8'));
        const sourcePageNumber = page.sourcePageIndex + 1;
        collectedPageNumbers.add(sourcePageNumber);
        pageMetadataBySource.set(sourcePageNumber, pageMetadata);
        emitProgress('collecting', pageIndex + 1, pageCount, collectedPageNumbers);
        const renderedPage = await resolveScanCleanupRenderedPage<string>({
            request,
            pageNumber: sourcePageNumber,
            pageMetadata,
            readOutputs: async () => {
                const outputs: IScanCleanupProducedOutput<string>[] = [];
                let intentionallyBlankOutputCount = 0;
                for (const [outputIndex, output] of page.outputs.entries()) {
                    // The sidecar publishes one raster per output and writes this
                    // metadata beside it, so its absence means the output half was
                    // never produced.
                    let metadataJson: string;
                    try {
                        metadataJson = await readFile(output.metadataPath, 'utf8');
                    } catch (error) {
                        if (!isErrnoException(error) || error.code !== 'ENOENT') {
                            throw error;
                        }
                        // Native resolves only the first output_count destinations
                        // for this page. The remaining plan entries are not produced
                        // outputs; when native also reports blank outputs, retain
                        // their explicit empty mapping.
                        if (outputIndex >= pageMetadata.outputCount) {
                            if (pageMetadata.blankOutputsSkipped > 0) {
                                intentionallyBlankOutputCount += 1;
                            }
                            continue;
                        }
                        throw new ScanCleanupMissingOutputError(
                            sourcePageNumber,
                            output.metadataPath,
                            'output metadata',
                            getErrorMessage(error),
                        );
                    }
                    const planePaths = {
                        composite: output.outputPath,
                        bilevel: output.bilevelOutputPath ?? undefined,
                        background: output.backgroundOutputPath ?? undefined,
                        'foreground-mask': output.foregroundMaskOutputPath ?? undefined,
                        'foreground-alpha': output.foregroundAlphaOutputPath ?? undefined,
                    };
                    outputs.push({
                        metadata: decodeNativeScanCleanupOutputMetadataJson(metadataJson),
                        compositePath: output.outputPath,
                        requirePlane: (role, description) =>
                            requireProducedRasterFile(requirePublishedRaster, planePaths[role], sourcePageNumber, description),
                        readLayerDimensions: (path, role) =>
                            role === 'background'
                                ? readPpmDimensions(path)
                                : role === 'foreground-alpha'
                                  ? readPgmDimensions(path)
                                  : readPbmDimensions(path),
                        ...(paths.pdfPageOpsBinary === undefined
                            ? {}
                            : {
                                  writeSourceFallbackComposite: async () => {
                                      const fallbackPath = join(
                                          scratch,
                                          `mixed-layer-fallback-${String(sourcePageNumber)}-${String(outputIndex)}.ppm`,
                                      );
                                      await writeFile(fallbackPath, FALLBACK_MIXED_LAYER_PPM);
                                      return fallbackPath;
                                  },
                              }),
                    });
                }
                return { outputs, intentionallyBlankOutputCount };
            },
            plannedDpi: pageDpi.get(sourcePageNumber) ?? plan.documentDpi,
            resolvePageOutputMode: plan.resolvePageOutputMode,
            pageGeometry: plan.pageGeometryByNumber.get(sourcePageNumber),
            detectedRaster: plan.detectedRasterByPage.get(sourcePageNumber),
            plannedSourceCleanupGeometry: page.options.sourceCleanupGeometry,
        });
        outputPages.push(...renderedPage.pageOutputs);
        pages.commit(renderedPage);
    }
    pages.finish();
    return { outputPages, pageMetadataBySource, emptyOutputMappings: pages.emptyOutputMappings };
}

// Executes an admitted page batch in the job's scratch. The caller owns geometry,
// progress, recovery retention and publication; this body owns bounded conversion.
async function executeScanCleanupBatch({
    request,
    paths,
    signal,
    policy,
    log,
    dependencies,
    emitProgress,
    pageNumbers,
    documentPageCount,
    preparedPdfPath,
    stagedPdfPath,
    scratch,
    summary,
    pageSizeStore,
    dpiDetails,
    documentCanvas,
    options,
    onRecoveryPending,
    sourceText,
    streamingChild,
    checkpoint,
    checkpointScopeKey,
    checkpointNativeToolIdentity,
    checkpointRasterIdentity,
    claimRetainedAnalysisRaster,
}: IScanCleanupBatchExecution): Promise<TScanCleanupSummary> {
    const pageCount = pageNumbers.length;
    const requirePublishedRaster = dependencies.requirePublishedRaster ?? requirePublishedRasterFile;
    const warn = createScanCleanupSummaryWarningReporter(summary, log);
    if (options.preserveOriginalQuality) {
        await runLosslessScanCleanup(
            request,
            paths,
            preparedPdfPath,
            [],
            pageNumbers,
            pageSizeStore,
            dpiDetails,
            scratch,
            stagedPdfPath,
            signal,
            emitProgress,
            log,
            policy,
            dependencies,
            {
                documentCanvas,
                onRecoveryPending,
                ...(streamingChild ? { streamingChildSourceText: sourceText } : {}),
            },
            summary,
        );
        if (streamingChild && summary.outputPages === 0) {
            return summary;
        }
        if ((await stat(stagedPdfPath)).size <= 0) {
            throw new ScanCleanupContractError('Lossless PDF assembler produced an empty file');
        }
        await validateStagedPdf(paths.qpdfBinary, stagedPdfPath, signal, log, dependencies.runQpdf);
        return summary;
    }
    const usesHostRaster =
        dependencies.renderScanPage !== undefined ||
        paths.rasterBackend === 'host' ||
        paths.pdftoppmBinary === SCAN_CLEANUP_HOST_RASTER_SENTINEL;
    const popplerPdfPath = usesHostRaster
        ? preparedPdfPath
        : await prepareScanCleanupBatchPopplerPdf({
              sourcePdfPath: preparedPdfPath,
              scratchDir: scratch,
              pageNumbers,
              pageSizeStore,
              pdftoppmBinary: paths.pdftoppmBinary,
              qpdfBinary: paths.qpdfBinary,
              runQpdf: dependencies.runQpdf,
              signal,
              log,
          });
    const finalPagePlan = await planScanCleanupFinalPages(
        {
            request,
            rasterSource: dpiDetails,
            pageSizeStore,
            rasterMaxPixels: policy.rasterMaxPixels,
            log,
            signal,
            probeGuardrail: (pageNumber, page) =>
                probeScanCleanupPopplerPageGuardrail(dependencies.renderPage, {
                    paths,
                    log,
                    pageNumber,
                    sourcePdfPath: popplerPdfPath,
                    ...(request.sourceRevision === undefined ? {} : { sourceRevision: request.sourceRevision }),
                    ...(request.sourceWitness === undefined ? {} : { sourceWitness: request.sourceWitness }),
                    scratchDir: scratch,
                    probeDpi: SCAN_CLEANUP_SIZE_PROBE_DPI,
                    pageGeometry: page,
                    signal,
                    ...(dependencies.renderScanPage === undefined ? {} : { renderScanPage: dependencies.renderScanPage }),
                    ...(dependencies.probeScanPageGeometry === undefined
                        ? {}
                        : { probeScanPageGeometry: dependencies.probeScanPageGeometry }),
                    onRecoveryPending,
                }),
        },
        pageNumbers,
    );
    const { rasterPlans, pageGeometryByNumber, detectedRasterByPage, resolvedPagePlanByNumber, analysisDpiByPage, resolvePageSourceDpi } =
        finalPagePlan;
    let availableScratchBytesPromise: Promise<number | null> | undefined;
    const readAvailableScratchBytesOnce = (directory: string) =>
        (availableScratchBytesPromise ??= dependencies.getAvailableScratchBytes(directory));
    const availableScratchBytes = await readAvailableScratchBytesOnce(scratch);
    const streamingConsumerConcurrency = (policy as IScanCleanupRuntimePolicy & { sidecarThreads?: number }).sidecarThreads;
    const streamingBudget = resolveStreamingRasterHandoffBudget({
        availableScratchBytes,
        rasterConcurrency: policy.rasterConcurrency,
        ...(streamingConsumerConcurrency === undefined ? {} : { consumerConcurrency: streamingConsumerConcurrency }),
        totalPages: Math.max(1, rasterPlans.length),
        ...(dependencies.streamingHandoff === undefined ? {} : { overrides: dependencies.streamingHandoff }),
    });
    const rasterHandoff = await resolveRasterHandoff(
        rasterPlans.map((plan) => ({
            renderDpi: plan.dpi,
            raster: plan.guardrail,
            additionalRenderDpis: [analysisDpiByPage.get(plan.pageNumber)!],
            additionalScratchBytes: estimateNativeOutputScratchBytes(plan.guardrail, plan.dpi),
            renderCopies: 1,
        })),
        scratch,
        readAvailableScratchBytesOnce,
        Math.min(rasterPlans.length, streamingBudget.maxInFlightPages),
    );
    logRasterHandoff(log, 'final', rasterHandoff);
    const pageDpi = new Map<number, number>();
    const trustedMrcLayersByPage = new Map<number, IPdfMrcLayers>();
    const trustedForegroundCandidates = rasterPlans.filter((plan) => {
        const candidacy = resolveScanCleanupSourceMrcCandidacy(
            request,
            plan,
            pageGeometryByNumber.get(plan.pageNumber)!,
            detectedRasterByPage.get(plan.pageNumber),
        );
        if (candidacy.geometryRejection !== undefined) {
            log(
                'debug',
                `Page ${String(plan.pageNumber)} will use raster reconstruction; ` +
                    `source MRC reuse is not proven (${candidacy.geometryRejection})`,
            );
        }
        return candidacy.eligible;
    });
    if (trustedForegroundCandidates.length > 0) {
        emitProgress('extracting', 0, trustedForegroundCandidates.length, []);
        const extractionStartedAt = performance.now();
        const acceptSourceMrcLayer = (pageNumber: number, layer: IPdfMrcLayers) => {
            const geometryRejection = resolveSourceMrcLayerRejection(pageGeometryByNumber.get(pageNumber)!, layer);
            if (geometryRejection === undefined) {
                trustedMrcLayersByPage.set(pageNumber, layer);
            } else {
                log(
                    'debug',
                    `Page ${String(pageNumber)} will use raster reconstruction; ` + `source MRC reuse is not proven (${geometryRejection})`,
                );
            }
        };
        if (dependencies.extractMrcLayersBatch !== undefined) {
            try {
                const layers = await dependencies.extractMrcLayersBatch({
                    pdfPath: preparedPdfPath,
                    targets: trustedForegroundCandidates.map((plan) => ({
                        pageNumber: plan.pageNumber,
                        selectionMaskOutputPath: join(scratch, `source-${plan.pageNumber}-mrc-selection.jb2e`),
                        backgroundOutputPath: join(scratch, `source-${plan.pageNumber}-mrc-background.ppm`),
                        foregroundOutputPath: join(scratch, `source-${plan.pageNumber}-mrc-foreground.jp2`),
                    })),
                    ...(paths.pdfPageOpsBinary === undefined ? {} : { pdfPageOpsBinary: paths.pdfPageOpsBinary }),
                    pdfImageCombineBinary: paths.pdfImageCombineBinary,
                    ...(dependencies.combineImagesToPdf === undefined ? {} : { combineImagesToPdf: dependencies.combineImagesToPdf }),
                    runPageOps: dependencies.runPageOps,
                    runCommand: dependencies.runCommand,
                    log,
                    rasterConcurrency: policy.rasterConcurrency,
                    signal,
                    onProgress: (completedPages, totalPages) => emitProgress('extracting', completedPages, totalPages),
                });
                for (const [pageNumber, layer] of layers) {
                    acceptSourceMrcLayer(pageNumber, layer);
                }
            } catch (error) {
                if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                    throw error;
                }
                if (isRecord(error) && error.code === 'SOURCE_REPLACED') {
                    throw error;
                }
                signal.throwIfAborted();
                if (isAbortError(error)) {
                    throw error;
                }
                warn('Compact source layers could not be read in a batch; ' + `using raster reconstruction (${getErrorMessage(error)})`);
                emitProgress('extracting', trustedForegroundCandidates.length, trustedForegroundCandidates.length);
            }
        } else {
            if (dependencies.extractMrcLayers === undefined) {
                throw new Error('PDF MRC layer extraction is unavailable');
            }
            const extractMrcLayers = dependencies.extractMrcLayers;
            let completedExtractions = 0;
            await mapScanCleanupRasterPages(trustedForegroundCandidates, policy.rasterConcurrency, async (plan) => {
                try {
                    const layers = await extractMrcLayers({
                        pdfPath: preparedPdfPath,
                        pageNumber: plan.pageNumber,
                        selectionMaskOutputPath: join(scratch, `source-${plan.pageNumber}-mrc-selection.png`),
                        backgroundOutputPath: join(scratch, `source-${plan.pageNumber}-mrc-background.png`),
                        foregroundOutputPath: join(scratch, `source-${plan.pageNumber}-mrc-foreground.jp2`),
                        ...(paths.pdfPageOpsBinary === undefined ? {} : { pdfPageOpsBinary: paths.pdfPageOpsBinary }),
                        runPageOps: dependencies.runPageOps,
                        log,
                        signal,
                    });
                    if (layers !== null) {
                        acceptSourceMrcLayer(plan.pageNumber, layers);
                    }
                } catch (error) {
                    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                        throw error;
                    }
                    if (isRecord(error) && error.code === 'SOURCE_REPLACED') {
                        throw error;
                    }
                    signal.throwIfAborted();
                    if (isAbortError(error)) {
                        throw error;
                    }
                    warn(
                        `Page ${String(plan.pageNumber)} could not reuse its compact MRC foreground; ` +
                            `using raster reconstruction (${getErrorMessage(error)})`,
                    );
                } finally {
                    completedExtractions += 1;
                    emitProgress('extracting', completedExtractions, trustedForegroundCandidates.length);
                }
            });
        }
        log(
            'debug',
            'Scan cleanup source-layer extraction reused ' +
                `${String(trustedMrcLayersByPage.size)}/${String(trustedForegroundCandidates.length)} ` +
                `candidate page(s) [${[...trustedMrcLayersByPage.keys()].join(',')}] ` +
                `in ${(performance.now() - extractionStartedAt).toFixed(0)} ms`,
        );
    }
    const pageInputs = rasterPlans.map((plan) => {
        pageDpi.set(plan.pageNumber, plan.dpi);
        const extension = rasterHandoff.format;
        const inputPath = join(scratch, `source-${plan.pageNumber}.${extension}`);
        const detectedRaster = detectedRasterByPage.get(plan.pageNumber);
        const trustedMrcLayers = trustedMrcLayersByPage.get(plan.pageNumber);
        const pageGeometry = pageGeometryByNumber.get(plan.pageNumber);
        return {
            inputPath,
            analysisInputPath: join(
                scratch,
                `source-${plan.pageNumber}-analysis-${analysisDpiByPage.get(plan.pageNumber)!}dpi.${extension}`,
            ),
            ...(trustedMrcLayers === undefined
                ? {}
                : {
                      trustedForegroundMaskPath: trustedMrcLayers.selectionMaskPath,
                      trustedMrcBackgroundPath: trustedMrcLayers.backgroundPath,
                  }),
            ...describeScanCleanupFinalPage(request, plan, {
                analysisDpi: analysisDpiByPage.get(plan.pageNumber)!,
                detectedRaster,
                pageGeometry,
                resolvedPagePlan: resolvedPagePlanByNumber.get(plan.pageNumber),
            }),
            pageMetadataPath: join(scratch, `clean-${plan.pageNumber}-page.json`),
            outputs: [0, 1].map((outputIndex) => ({
                allowPdfPlacement: true,
                outputPath: join(scratch, `clean-${plan.pageNumber}-${outputIndex}.png`),
                metadataPath: join(scratch, `clean-${plan.pageNumber}-${outputIndex}.json`),
                bilevelOutputPath: join(scratch, `clean-${plan.pageNumber}-${outputIndex}.pbm`),
                backgroundOutputPath: join(scratch, `clean-${plan.pageNumber}-${outputIndex}-background.ppm`),
                foregroundMaskOutputPath: join(scratch, `clean-${plan.pageNumber}-${outputIndex}-mask.pbm`),
                foregroundAlphaOutputPath: join(scratch, `clean-${plan.pageNumber}-${outputIndex}-alpha.pgm`),
            })),
        };
    });
    // The document-wide planning above is intentionally complete before
    // any native work starts. Native page work is replayed in bounded
    // manifests below, so a long source document keeps the same canvas,
    // modes, and placement while native residency remains bounded.
    const renderedPageNumbers = new Set<number>();
    const rasterizedPageNumbers = new Set<number>();
    const manifestPageBySource = new Map<number, INativeScanCleanupPageV3>();
    const fullManifest =
        pageInputs.length === 0
            ? null
            : buildRunnableNativeScanCleanupManifest({
                  operation: 'render',
                  renderMode: 'final',
                  canvasScope: 'document',
                  qualityPath: 'raster',
                  hostMemoryBytes: policy.totalRamBytes,
                  options,
                  ...(policy.rasterMaxPixels === undefined ? {} : { rasterMaxPixels: policy.rasterMaxPixels }),
                  ...(documentCanvas === null ? {} : { documentCanvas }),
                  experimental: {
                      autoDewarp: request.options.autoDewarp ?? false,
                      ...(request.options.autoDewarpDepth === undefined ? {} : { autoDewarpDepth: request.options.autoDewarpDepth }),
                  },
                  pages: pageInputs,
                  allowedPathRoot: scratch,
              });
    const allManifestPages = fullManifest?.pages ?? [];
    for (const page of allManifestPages) {
        manifestPageBySource.set(page.sourcePageIndex + 1, page);
    }
    const renderPlanSignature =
        checkpoint === undefined
            ? null
            : computeScanCleanupRenderPlanSignature({
                  documentCanvas,
                  rasterFormat: rasterHandoff.format,
                  nativeToolIdentity: checkpointNativeToolIdentity,
                  rasterIdentity: checkpointRasterIdentity,
                  sourceRevision: request.sourceRevision ?? null,
                  pages: allManifestPages.map((page, index) => {
                      const plan = rasterPlans[index];
                      const geom = plan === undefined ? undefined : pageGeometryByNumber.get(plan.pageNumber);
                      const hostGeom = geom !== undefined && plan !== undefined ? resolveScanCleanupHostPageGeometry(geom, plan.dpi) : null;
                      return {
                          sourcePageIndex: page.sourcePageIndex,
                          analysisDpi: page.analysisDpi ?? null,
                          options: page.options,
                          documentPrior: page.documentPrior ?? null,
                          pdfPage: page.pdfPage ?? null,
                          hasTrustedMrc: page.trustedForegroundMaskPath != null && page.trustedMrcBackgroundPath != null,
                          ...(hostGeom === null
                              ? {}
                              : {
                                    rasterGrid: hostGeom.grid,
                                    rasterBox: hostGeom.box,
                                    ...(hostGeom.slice === undefined ? {} : { rasterRoi: hostGeom.slice }),
                                    rasterDpi: hostGeom.physicalDpi,
                                    rasterRotation: hostGeom.rotation,
                                }),
                      };
                  }),
              });
    let restoredPages = new Set<number>();
    const executedScanCleanupModules: IScanCleanupExecutedEngineModule[] = [];
    if (checkpoint !== undefined && renderPlanSignature !== null && checkpoint.resumed) {
        const expectedPageNumbers = rasterPlans.map((plan) => plan.pageNumber);
        if (usesHostRaster) {
            const candidatePages = await checkpoint.listRestorableCompletedPages(
                expectedPageNumbers,
                renderPlanSignature,
                checkpointScopeKey,
            );
            if (candidatePages.size > 0) {
                const expectedRasterBackendsByPage = new Map<number, IScanCleanupExpectedPageRasterBackends>();
                const resolveExpectedBackend = dependencies.resolveExpectedRasterBackend;
                const paint = checkpointRasterIdentity?.paintPolicy;
                const paintPrecludesOp47 =
                    paint !== undefined &&
                    (paint.annotations !== 'disable' ||
                        paint.layerPolicy !== 'pdf-default' ||
                        paint.intent !== 'display' ||
                        paint.channels !== 3);
                const wasmUnavailable = checkpointRasterIdentity?.pageOpsWasmSha256 === null;
                for (const plan of rasterPlans) {
                    if (!candidatePages.has(plan.pageNumber)) {
                        continue;
                    }
                    signal.throwIfAborted();
                    const geom = pageGeometryByNumber.get(plan.pageNumber);
                    const hostGeom = geom !== undefined ? resolveScanCleanupHostPageGeometry(geom, plan.dpi) : null;
                    const analysisDpi = analysisDpiByPage.get(plan.pageNumber)!;
                    const { limits, analysisLimits } = resolveScanCleanupStreamingRenderLimits(
                        plan.guardrail,
                        plan.dpi,
                        analysisDpi,
                        resolveScanCleanupPipelineMaxPixels(plan.resolvedOutputMode, policy.rasterMaxPixels),
                    );
                    const primaryWidthPx = hostGeom?.expectedWidthPx ?? limits.expectedWidthPx;
                    const primaryHeightPx = hostGeom?.expectedHeightPx ?? limits.expectedHeightPx;
                    const analysisRenderedSeparately =
                        analysisDpi !== plan.dpi ||
                        primaryWidthPx > analysisLimits.maxDimensionPx ||
                        primaryHeightPx > analysisLimits.maxDimensionPx ||
                        primaryWidthPx * primaryHeightPx > analysisLimits.maxPixels;
                    const limitPreset =
                        plan.resolvedOutputMode === 'bw' ? ('scanCleanupConversionBw' as const) : ('scanCleanupConversionTonal' as const);
                    const op47DeterministicallyUnavailable =
                        wasmUnavailable || paintPrecludesOp47 || normalizeScanCleanupUserUnit(geom?.userUnit) !== 1;
                    const resolvePlaneBackend = async (
                        physicalDpi: number,
                        planeLimits: typeof limits,
                        planePreset?: 'scanCleanupConversionBw' | 'scanCleanupConversionTonal',
                    ): Promise<TScanCleanupRasterBackend | null> => {
                        if (resolveExpectedBackend !== undefined) {
                            return await resolveExpectedBackend({
                                sourcePdfPath: popplerPdfPath,
                                pageNumber: plan.pageNumber,
                                physicalDpi,
                                pageGeometry: geom,
                                limits: planeLimits,
                                ...(planePreset === undefined ? {} : { limitPreset: planePreset }),
                                signal,
                            });
                        }
                        return op47DeterministicallyUnavailable ? 'host' : null;
                    };
                    const primaryBackend = await resolvePlaneBackend(plan.dpi, limits, limitPreset);
                    const analysisBackend = analysisRenderedSeparately
                        ? await resolvePlaneBackend(analysisDpi, analysisLimits, undefined)
                        : undefined;
                    expectedRasterBackendsByPage.set(plan.pageNumber, {
                        rasterBackend: primaryBackend,
                        ...(analysisRenderedSeparately ? { analysisRasterBackend: analysisBackend ?? null } : {}),
                    });
                }
                restoredPages = await checkpoint.restoreCompletedPages(
                    scratch,
                    expectedPageNumbers,
                    renderPlanSignature,
                    checkpointScopeKey,
                    expectedRasterBackendsByPage,
                    (restoredPage) => {
                        if (restoredPage.executedEngineModules !== undefined) {
                            executedScanCleanupModules.push(...restoredPage.executedEngineModules);
                        }
                    },
                );
            }
        } else {
            restoredPages = await checkpoint.restoreCompletedPages(
                scratch,
                expectedPageNumbers,
                renderPlanSignature,
                checkpointScopeKey,
                undefined,
                (restoredPage) => {
                    if (restoredPage.executedEngineModules !== undefined) {
                        executedScanCleanupModules.push(...restoredPage.executedEngineModules);
                    }
                },
            );
        }
    }
    for (const restoredPageNumber of restoredPages) {
        rasterizedPageNumbers.add(restoredPageNumber);
        renderedPageNumbers.add(restoredPageNumber);
    }
    if (restoredPages.size > 0) {
        log(
            'debug',
            `Scan cleanup resumed ${String(restoredPages.size)}/${String(rasterPlans.length)} ` +
                'completed page(s) from witness-bound checkpoint',
        );
        emitProgress('rendering', renderedPageNumbers.size, pageCount, renderedPageNumbers, {
            rasterizedUnits: rasterizedPageNumbers.size,
        });
    }

    interface IStreamingPageWorkItem {
        plan: TScanCleanupFinalPagePlan;
        pageInput: (typeof pageInputs)[number];
        manifestPage: INativeScanCleanupPageV3;
    }

    const pendingItems: IStreamingPageWorkItem[] = [];
    for (let index = 0; index < rasterPlans.length; index += 1) {
        const plan = rasterPlans[index]!;
        if (restoredPages.has(plan.pageNumber)) {
            continue;
        }
        pendingItems.push({
            plan,
            pageInput: pageInputs[index]!,
            manifestPage: allManifestPages[index]!,
        });
    }

    if (pendingItems.length > 0 && fullManifest !== null) {
        const requiresWholeDocumentManifest = request.options.matchPageSize && documentCanvas === null;
        const activeStreamingBudget = resolveStreamingRasterHandoffBudget({
            availableScratchBytes,
            rasterConcurrency: policy.rasterConcurrency,
            ...(streamingConsumerConcurrency === undefined ? {} : { consumerConcurrency: streamingConsumerConcurrency }),
            totalPages: pendingItems.length,
            serializeStages: (policy as IScanCleanupRuntimePolicy & { serializeStages?: boolean }).serializeStages === true,
            ...(requiresWholeDocumentManifest
                ? {
                      overrides: {
                          ...dependencies.streamingHandoff,
                          maxChunkPages: pendingItems.length,
                          maxInFlightPages: Math.max(
                              pendingItems.length,
                              dependencies.streamingHandoff?.maxInFlightPages ?? pendingItems.length,
                          ),
                      },
                  }
                : dependencies.streamingHandoff === undefined
                  ? {}
                  : { overrides: dependencies.streamingHandoff }),
        });
        const eligibleInkCalibrationPages = collectEligibleInkCalibrationPages(allManifestPages);
        const inkPriorEligible = eligibleInkCalibrationPages.length >= MINIMUM_DOCUMENT_INK_PRIOR_PAGES;
        let resolvedDocumentInkPrior: TNativeScanCleanupDocumentInkPriorV3 | null =
            inkPriorEligible && checkpoint !== undefined && renderPlanSignature !== null
                ? await checkpoint.getDocumentInkPrior(renderPlanSignature, checkpointScopeKey)
                : null;
        let renderingStarted = restoredPages.size > 0;
        if (!renderingStarted) {
            emitProgress('rasterizing', rasterizedPageNumbers.size, pageCount, renderedPageNumbers);
        }
        const renderer = rasterHandoff.format === 'ppm' ? dependencies.renderPagePpm : dependencies.renderPage;
        const estimateStagedPageBytes = (item: IStreamingPageWorkItem) => {
            const analysisDpi = analysisDpiByPage.get(item.plan.pageNumber)!;
            const rawEstimate = estimateRawRasterBytes(
                [
                    {
                        renderDpi: item.plan.dpi,
                        raster: item.plan.guardrail,
                        // Always reserve conservatively for both primary and analysis
                        // rasters: even at equal DPI, link() may fall back to
                        // copyFile(), and PNG fallback may be incompressible. Actual
                        // stat() bytes reconcile the reservation right after staging.
                        additionalRenderDpis: [analysisDpi],
                        renderCopies: 1,
                    },
                ],
                1,
            );
            return rawEstimate === null ? 1 : rawEstimate;
        };
        const stagedFileSizes = new Map<
            number,
            {
                inputBytes: number;
                analysisBytes: number;
                sharedInode: boolean;
            }
        >();
        const rasterBackendsByPage = new Map<
            number,
            {
                rasterBackend?: TScanCleanupRasterBackend | undefined;
                analysisRasterBackend?: TScanCleanupRasterBackend | undefined;
            }
        >();
        const analysisClaimReleaseByPage = new Map<number, () => Promise<void>>();
        const releaseAnalysisClaimForPage = (pageNumber: number): Promise<void> | undefined => {
            const release = analysisClaimReleaseByPage.get(pageNumber);
            if (release === undefined) {
                return undefined;
            }
            analysisClaimReleaseByPage.delete(pageNumber);
            return release();
        };
        let resolvedAnalysisRecipeDigestPromise: Promise<string | null> | undefined;
        const resolveAnalysisRasterRecipeDigest = (): Promise<string | null> => {
            resolvedAnalysisRecipeDigestPromise ??= (async () => {
                const identity =
                    checkpointRasterIdentity !== undefined
                        ? checkpointRasterIdentity
                        : dependencies.resolveRasterProducerIdentity !== undefined
                          ? await dependencies.resolveRasterProducerIdentity()
                          : null;
                return identity === null || identity === undefined ? null : computeScanCleanupRasterRecipeDigest(identity);
            })().catch(() => null);
            return resolvedAnalysisRecipeDigestPromise;
        };
        const claimAnalysisRasterForBatch: TScanCleanupClaimRetainedAnalysisRaster | undefined =
            claimRetainedAnalysisRaster === undefined || !usesHostRaster
                ? undefined
                : async (claimInput) => {
                      const rasterRecipeDigest = await resolveAnalysisRasterRecipeDigest();
                      if (rasterRecipeDigest === null) {
                          return null;
                      }
                      return claimRetainedAnalysisRaster({
                          ...claimInput,
                          rasterRecipeDigest,
                          resolveExpectedBackend: async () => {
                              if (dependencies.resolveExpectedRasterBackend === undefined) {
                                  return null;
                              }
                              return dependencies.resolveExpectedRasterBackend({
                                  sourcePdfPath: claimInput.sourcePdfPath,
                                  pageNumber: claimInput.pageNumber,
                                  physicalDpi: claimInput.physicalDpi,
                                  pageGeometry: claimInput.pageGeometry,
                                  limits: claimInput.limits,
                                  signal: claimInput.signal,
                              });
                          },
                      });
                  };
        const cleanupStagedItems = async (stagedItems: readonly IStreamingPageWorkItem[]) => {
            const targets: Array<{
                pageNumber: number;
                kind: 'input' | 'analysis';
                path: string;
            }> = [];
            for (const item of stagedItems) {
                targets.push({
                    pageNumber: item.plan.pageNumber,
                    kind: 'input',
                    path: item.pageInput.inputPath,
                });
                if (item.pageInput.analysisInputPath !== item.pageInput.inputPath) {
                    targets.push({
                        pageNumber: item.plan.pageNumber,
                        kind: 'analysis',
                        path: item.pageInput.analysisInputPath,
                    });
                }
            }
            const results = await Promise.allSettled(targets.map((target) => rm(target.path, { force: true })));
            const claimReleases: Array<Promise<void>> = [];
            for (const item of stagedItems) {
                const claimRelease = releaseAnalysisClaimForPage(item.plan.pageNumber);
                if (claimRelease !== undefined) {
                    claimReleases.push(claimRelease);
                }
            }
            if (claimReleases.length > 0) {
                await observeScanCleanupAnalysisReleasePromises(claimReleases, log);
            }
            const failedByPage = new Map<
                number,
                {
                    inputFailed: boolean;
                    analysisFailed: boolean;
                }
            >();
            let firstError: unknown;
            for (const [index, outcome] of results.entries()) {
                if (outcome.status === 'fulfilled') {
                    continue;
                }
                const code = (outcome.reason as NodeJS.ErrnoException | null)?.code;
                if (code === 'ENOENT') {
                    continue;
                }
                const target = targets[index]!;
                firstError ??= outcome.reason;
                const entry = failedByPage.get(target.pageNumber) ?? {
                    inputFailed: false,
                    analysisFailed: false,
                };
                if (target.kind === 'input') {
                    entry.inputFailed = true;
                } else {
                    entry.analysisFailed = true;
                }
                failedByPage.set(target.pageNumber, entry);
                log('warn', `Failed to remove consumed scan cleanup scratch raster ${target.path}: ${getErrorMessage(outcome.reason)}`);
            }
            let unreclaimedBytes = 0;
            for (const item of stagedItems) {
                const pageNumber = item.plan.pageNumber;
                const sizes = stagedFileSizes.get(pageNumber);
                const failed = failedByPage.get(pageNumber);
                if (failed === undefined) {
                    stagedFileSizes.delete(pageNumber);
                    continue;
                }
                if (sizes !== undefined) {
                    if (sizes.sharedInode) {
                        if (failed.inputFailed || failed.analysisFailed) {
                            unreclaimedBytes += sizes.inputBytes;
                        }
                    } else {
                        if (failed.inputFailed) {
                            unreclaimedBytes += sizes.inputBytes;
                        }
                        if (failed.analysisFailed) {
                            unreclaimedBytes += sizes.analysisBytes;
                        }
                    }
                }
            }
            return {
                unreclaimedBytes,
                ...(firstError === undefined ? {} : { error: firstError }),
            };
        };
        try {
            await runBoundedRasterProducerConsumer({
                items: pendingItems,
                budget: activeStreamingBudget,
                signal,
                estimateItemBytes: estimateStagedPageBytes,
                produce: async (item, _index, operationSignal) => {
                    operationSignal.throwIfAborted();
                    const { plan, pageInput } = item;
                    const guardrail = plan.guardrail;
                    const analysisDpi = analysisDpiByPage.get(plan.pageNumber)!;
                    const { limits, analysisLimits } = resolveScanCleanupStreamingRenderLimits(
                        guardrail,
                        plan.dpi,
                        analysisDpi,
                        resolveScanCleanupPipelineMaxPixels(plan.resolvedOutputMode, policy.rasterMaxPixels),
                    );
                    try {
                        const limitPreset =
                            plan.resolvedOutputMode === 'bw'
                                ? ('scanCleanupConversionBw' as const)
                                : ('scanCleanupConversionTonal' as const);
                        const renderedRasters = await renderScanCleanupConversionPageRasters(renderer, {
                            paths,
                            log,
                            pageNumber: plan.pageNumber,
                            sourcePdfPath: popplerPdfPath,
                            ...(request.sourceRevision === undefined ? {} : { sourceRevision: request.sourceRevision }),
                            ...(request.sourceWitness === undefined ? {} : { sourceWitness: request.sourceWitness }),
                            pageGeometry: pageGeometryByNumber.get(plan.pageNumber),
                            signal: operationSignal,
                            onRecoveryPending,
                            ...(dependencies.renderScanPage === undefined ? {} : { renderScanPage: dependencies.renderScanPage }),
                            ...(claimAnalysisRasterForBatch === undefined
                                ? {}
                                : { claimRetainedAnalysisRaster: claimAnalysisRasterForBatch }),
                            limitPreset,
                            inputPath: pageInput.inputPath,
                            analysisInputPath: pageInput.analysisInputPath,
                            planDpi: plan.dpi,
                            analysisDpi,
                            limits,
                            analysisLimits,
                            format: rasterHandoff.format,
                        });
                        if (renderedRasters.releaseAnalysisClaim !== undefined) {
                            analysisClaimReleaseByPage.set(plan.pageNumber, renderedRasters.releaseAnalysisClaim);
                        }
                        pageInput.analysisInputPath = renderedRasters.analysisInputPath;
                        item.manifestPage.analysisInputPath = renderedRasters.analysisInputPath;
                        if (renderedRasters.primaryResult !== undefined || renderedRasters.analysisResult !== undefined) {
                            rasterBackendsByPage.set(plan.pageNumber, {
                                ...(renderedRasters.primaryResult === undefined
                                    ? {}
                                    : { rasterBackend: renderedRasters.primaryResult.backend }),
                                ...(renderedRasters.analysisRenderedSeparately && renderedRasters.analysisResult !== undefined
                                    ? { analysisRasterBackend: renderedRasters.analysisResult.backend }
                                    : {}),
                            });
                        }
                        const sharedInode = pageInput.analysisInputPath === pageInput.inputPath;
                        const inputStat = await stat(pageInput.inputPath);
                        const analysisStat = sharedInode ? inputStat : await stat(pageInput.analysisInputPath);
                        const actualBytes = sharedInode ? inputStat.size : inputStat.size + analysisStat.size;
                        stagedFileSizes.set(plan.pageNumber, {
                            inputBytes: inputStat.size,
                            analysisBytes: analysisStat.size,
                            sharedInode,
                        });
                        rasterizedPageNumbers.add(plan.pageNumber);
                        if (!renderingStarted) {
                            emitProgress('rasterizing', rasterizedPageNumbers.size, pageCount, rasterizedPageNumbers);
                        }
                        return {
                            staged: item,
                            actualBytes,
                        };
                    } catch (error) {
                        if (getUnprovenNativeTerminationDetail(error) === undefined) {
                            await cleanupStagedItems([item]);
                        }
                        throw error;
                    }
                },
                consumeChunk: async (chunkItems, chunkIndex, operationSignal) => {
                    const needsInkPriorForChunk =
                        inkPriorEligible &&
                        (chunkItems.length < allManifestPages.length || checkpoint !== undefined || resolvedDocumentInkPrior !== null);
                    const chunkManifest = {
                        ...fullManifest,
                        ...(needsInkPriorForChunk
                            ? resolvedDocumentInkPrior !== null
                                ? { documentInkPrior: resolvedDocumentInkPrior }
                                : { inkCalibrationPages: eligibleInkCalibrationPages }
                            : {}),
                        pages: chunkItems.map((item) => item.manifestPage),
                    };
                    const manifestPath = join(scratch, `cleanup-manifest-${String(chunkIndex)}.json`);
                    await writeFile(manifestPath, JSON.stringify(chunkManifest));
                    const analysisReleasePromises: Array<Promise<void>> = [];
                    const releasedAnalysisPages = new Set<number>();
                    const sourcePageNumberByManifestIndex = new Map(chunkItems.map((item, index) => [index + 1, item.plan.pageNumber]));
                    const analysisPathBySourcePage = new Map(
                        chunkItems
                            .filter((item) => item.pageInput.analysisInputPath !== item.pageInput.inputPath)
                            .map((item) => [item.plan.pageNumber, item.pageInput.analysisInputPath]),
                    );
                    const activePages = createScanCleanupActivePageTracker();
                    const reportNativeProgress = (nativeProgress: TNativeScanCleanupProgressV3) => {
                        if (nativeProgress.stage === 'page-started' && nativeProgress.pageNumber !== undefined) {
                            const sourcePageNumber = sourcePageNumberByManifestIndex.get(nativeProgress.pageNumber);
                            if (sourcePageNumber !== undefined) {
                                activePages.start(sourcePageNumber);
                                emitProgress('rendering', renderedPageNumbers.size, pageCount, renderedPageNumbers, {
                                    rasterizedUnits: rasterizedPageNumbers.size,
                                    ...activePages.snapshot(),
                                });
                            }
                            return;
                        }
                        if (
                            nativeProgress.stage === 'page-stage' &&
                            nativeProgress.pageNumber !== undefined &&
                            nativeProgress.subPageStage !== undefined
                        ) {
                            const sourcePageNumber = sourcePageNumberByManifestIndex.get(nativeProgress.pageNumber);
                            if (sourcePageNumber !== undefined) {
                                activePages.setStage(sourcePageNumber, nativeProgress.subPageStage);
                                emitProgress('rendering', renderedPageNumbers.size, pageCount, renderedPageNumbers, {
                                    rasterizedUnits: rasterizedPageNumbers.size,
                                    ...activePages.snapshot(),
                                });
                            }
                            return;
                        }
                        if (nativeProgress.stage !== 'page-complete') {
                            return;
                        }
                        if (nativeProgress.pageNumber !== undefined) {
                            const sourcePageNumber = sourcePageNumberByManifestIndex.get(nativeProgress.pageNumber);
                            if (sourcePageNumber === undefined) {
                                throw new Error(`Native cleanup reported unknown manifest page index ${String(nativeProgress.pageNumber)}`);
                            }
                            activePages.finish(sourcePageNumber);
                            renderedPageNumbers.add(sourcePageNumber);
                            if (!releasedAnalysisPages.has(sourcePageNumber)) {
                                releasedAnalysisPages.add(sourcePageNumber);
                                const analysisPath = analysisPathBySourcePage.get(sourcePageNumber);
                                if (analysisPath !== undefined) {
                                    const release = rm(analysisPath, { force: true });
                                    // Attach a handler immediately so a sidecar failure
                                    // cannot turn a best-effort scratch release into an
                                    // unhandled rejection before the chunk barrier
                                    // has a chance to observe it.
                                    void release.catch(() => undefined);
                                    analysisReleasePromises.push(release);
                                }
                                const claimRelease = releaseAnalysisClaimForPage(sourcePageNumber);
                                if (claimRelease !== undefined) {
                                    void claimRelease.catch(() => undefined);
                                    analysisReleasePromises.push(claimRelease);
                                }
                            }
                        }
                        emitProgress('rendering', renderedPageNumbers.size, pageCount, renderedPageNumbers, {
                            rasterizedUnits: rasterizedPageNumbers.size,
                            ...activePages.snapshot(),
                        });
                    };
                    renderingStarted = true;
                    emitProgress('rendering', renderedPageNumbers.size, pageCount, renderedPageNumbers, {
                        rasterizedUnits: rasterizedPageNumbers.size,
                    });
                    const sidecarMaxThreads =
                        (policy as IScanCleanupRuntimePolicy & { sidecarThreads?: number }).sidecarThreads ??
                        Math.max(1, Math.floor(policy.rasterConcurrency));
                    const serializeStages = (policy as IScanCleanupRuntimePolicy & { serializeStages?: boolean }).serializeStages === true;
                    const overlappingProducerResidentBytes = serializeStages
                        ? 0
                        : ((policy as IScanCleanupRuntimePolicy & { overlappingProducerResidentBytes?: number })
                              .overlappingProducerResidentBytes ??
                          Math.max(1, Math.floor(policy.rasterConcurrency)) *
                              (policy.rasterMaxPixels ?? resolveScanCleanupPipelineMaxPixels()) *
                              4);
                    const chunkExecutedModules: IScanCleanupExecutedEngineModule[] = [];
                    try {
                        await dependencies.runSidecar(paths.scanCleanupBinary, manifestPath, operationSignal, log, reportNativeProgress, {
                            allowedPathRoot: scratch,
                            disposableScratchPublication: true,
                            maxThreads: sidecarMaxThreads,
                            ...(overlappingProducerResidentBytes > 0
                                ? { reservedProducerResidentBytes: overlappingProducerResidentBytes }
                                : {}),
                            onRecoveryPending,
                            onResult: (result) => {
                                if (result.documentInkPrior !== undefined) {
                                    resolvedDocumentInkPrior = result.documentInkPrior;
                                }
                                if (result.executedEngineModules !== undefined) {
                                    executedScanCleanupModules.push(...result.executedEngineModules);
                                    chunkExecutedModules.push(...result.executedEngineModules);
                                }
                            },
                        });
                    } finally {
                        activePages.clear();
                        await observeScanCleanupAnalysisReleasePromises(analysisReleasePromises, log);
                    }
                    for (const item of chunkItems) {
                        renderedPageNumbers.add(item.plan.pageNumber);
                    }
                    if (checkpoint !== undefined && renderPlanSignature !== null) {
                        const commitEntries = await Promise.all(
                            chunkItems.map(async (item) => {
                                const backends = rasterBackendsByPage.get(item.plan.pageNumber);
                                return {
                                    pageNumber: item.plan.pageNumber,
                                    ...(backends?.rasterBackend === undefined ? {} : { rasterBackend: backends.rasterBackend }),
                                    ...(backends?.analysisRasterBackend === undefined
                                        ? {}
                                        : { analysisRasterBackend: backends.analysisRasterBackend }),
                                    ...(chunkExecutedModules.length === 0 ? {} : { executedEngineModules: chunkExecutedModules }),
                                    artifacts: await collectExistingPageCheckpointArtifacts(item.manifestPage),
                                };
                            }),
                        );
                        await checkpoint.commitCompletedPages(
                            commitEntries,
                            renderPlanSignature,
                            checkpointScopeKey,
                            resolvedDocumentInkPrior,
                        );
                    }
                },
                cleanupStaged: cleanupStagedItems,
            });
        } finally {
            if (analysisClaimReleaseByPage.size > 0) {
                const leftoverClaims: Array<Promise<void>> = [];
                for (const pageNumber of [...analysisClaimReleaseByPage.keys()]) {
                    const release = releaseAnalysisClaimForPage(pageNumber);
                    if (release !== undefined) {
                        leftoverClaims.push(release);
                    }
                }
                await observeScanCleanupAnalysisReleasePromises(leftoverClaims, log);
            }
        }
    }
    const { outputPages, pageMetadataBySource, emptyOutputMappings } = await collectRenderedCleanupOutputs(
        { request, paths, scratch, summary, emitProgress, pageNumbers },
        finalPagePlan,
        allManifestPages,
        pageDpi,
        requirePublishedRaster,
        warn,
    );
    summary.outputPages = outputPages.length;
    if (outputPages.length === 0) {
        if (!streamingChild) {
            throw createScanCleanupEmptyOutputError(request.options.skipBlankPages, pageNumbers, pageMetadataBySource);
        }
        const confirmed = countConfirmedBlankSources(request.options.skipBlankPages, pageNumbers, pageMetadataBySource);
        if (confirmed === null) {
            throw new ScanCleanupContractError('evb-scan-cleanup produced no output pages');
        }
        streamingChild.confirmedBlankSources += confirmed;
    }
    const combineManifestPages = outputPages.map((output) =>
        serializeScanCleanupCombinePage(planScanCleanupCombinePage(output, trustedMrcLayersByPage.get(output.sourcePageNumber))),
    );
    const hasCompactSourcePages = outputPages.some((output) => output.preservedSource !== undefined);
    const outputMappings = buildScanCleanupOutputMappings(outputPages, emptyOutputMappings);
    const nativeOptionsBySource = new Map([...manifestPageBySource].map(([sourcePage, page]) => [sourcePage, page.options] as const));
    const isHostWasmImageCombine = isHostWasmPdfImageCombinePath(paths.pdfImageCombineBinary);
    const assemblerBackend =
        request.assemblyBackend ??
        paths.assemblyBackend ??
        (hasCompactSourcePages
            ? isScanCleanupCliFallbackSentinel(paths.pdfPageOpsBinary)
                ? 'cli-fallback-qpdf-page-ops'
                : 'native-pdf-page-ops'
            : isScanCleanupCliFallbackSentinel(paths.pdfImageCombineBinary)
              ? 'cli-fallback-wasm-or-img2pdf-qpdf'
              : isHostWasmImageCombine
                ? 'host-wasm-pdf-image-combine'
                : 'native-pdf-image-combine');
    const transportMode = request.transportMode ?? paths.transportMode ?? (rasterHandoff.format === 'ppm' ? 'file-ppm' : 'file-png');
    const buildIds = await buildScanCleanupStampBuildIds({
        paths,
        assemblerBackend,
        transportMode,
        ...(dependencies.hashNativeBinary === undefined ? {} : { hashNativeBinary: dependencies.hashNativeBinary }),
        ...(request.provenance === undefined ? {} : { reusableNativeBinarySha256s: request.provenance.nativeBinarySha256s }),
        ...(executedScanCleanupModules.length === 0 ? {} : { executedScanCleanupModules }),
    });
    const { stamp, stampHex: provenanceStampHex } = buildScanCleanupConversionProvenanceStamp({
        options,
        pageNumbers,
        qualityPath: 'raster',
        sourceSha256: request.provenance?.sourceSha256 ?? (await sha256ScanCleanupFile(preparedPdfPath)),
        nativeOptionsBySource,
        pageMetadataBySource,
        outputMappings,
        buildIds,
    });
    await writeFile(join(scratch, 'scan-cleanup-provenance-stamp.json'), `${JSON.stringify(stamp, null, 2)}\n`);
    if (outputPages.length === 0) {
        // An empty batch of a multi-batch run still accounts for its pages in
        // the run's stamp and mappings; it has no PDF to assemble.
        await writeFile(
            join(scratch, 'scan-cleanup-representation-report.json'),
            JSON.stringify(emptyScanCleanupBatchReport((await stat(preparedPdfPath)).size, outputMappings)),
        );
        return summary;
    }
    const combineManifest = buildScanCleanupCompactManifest(combineManifestPages, provenanceStampHex);
    const combineManifestEnvelopePath = join(scratch, 'combine-manifest.json');
    const combineManifestLegacyPath = join(scratch, 'combine-manifest.tsv');
    await Promise.all([
        writeFile(combineManifestEnvelopePath, serializeScanCleanupCompactManifest(combineManifest)),
        writeFile(combineManifestLegacyPath, serializeLegacyScanCleanupCompactManifest(combineManifest)),
    ]);
    const combineManifestPath = paths.provenanceStampSupport === false ? combineManifestLegacyPath : combineManifestEnvelopePath;
    emitProgress('assembling', 0, outputPages.length, []);
    const rasterizedPdfPath = hasCompactSourcePages ? join(scratch, 'rasterized-cleaned.pdf') : stagedPdfPath;
    if (isHostWasmImageCombine && dependencies.combineCompactManifest === undefined) {
        throw new ScanCleanupContractError(
            `Host WASM scan cleanup assembly requires combineCompactManifest dependency for ${paths.pdfImageCombineBinary}`,
        );
    }
    const useHostWasmCombine = isHostWasmImageCombine && dependencies.combineCompactManifest !== undefined;
    const runCombineCommand = async (runCommand: IRunScanCleanupPipelineDependencies['runCommand']): Promise<void> => {
        if (useHostWasmCombine) {
            await dependencies.combineCompactManifest!({
                wasmPath: paths.pdfImageCombineBinary,
                manifestPath: combineManifestPath,
                outputPath: rasterizedPdfPath,
                outputPageCount: outputPages.length,
                maxOutputBytes: resolveCombineOutputByteCap(outputPages.length),
                signal,
                timeoutMs: SCAN_CLEANUP_ASSEMBLY_STEP_TIMEOUT_MS,
                onProgress: (processed, total) => emitProgress('assembling', processed, total),
                log,
            });
            return;
        }
        await runCommand(
            paths.pdfImageCombineBinary,
            ['--output', rasterizedPdfPath, '--compact-manifest', combineManifestPath, '--json-progress'],
            {
                signal,
                commandLabel: 'evb-pdf-image-combine(scan-cleanup)',
                timeoutMs: SCAN_CLEANUP_ASSEMBLY_STEP_TIMEOUT_MS,
                env: {
                    ...process.env,
                    ...resolveScanCleanupCombineEnv(outputPages.length),
                },
                onStdout: createPdfCombineProgressHandler(
                    outputPages.length,
                    (processed, total) => emitProgress('assembling', processed, total),
                    (line) => log('debug', `Ignoring malformed scan cleanup combine progress: ${line}`),
                ),
                log,
            },
        );
    };
    if (outputPages.length > 1 && dependencies.runWithCombineLease !== undefined) {
        await dependencies.runWithCombineLease(outputPages.length, signal, runCombineCommand);
    } else {
        await runCombineCommand(dependencies.runCommand);
    }
    const textLayerPlan = buildScanCleanupTextLayerPlanFromPageSizeMap(outputPages, pageGeometryByNumber);
    await assembleWithCompactSourcePages(
        outputPages,
        paths,
        preparedPdfPath,
        rasterizedPdfPath,
        stagedPdfPath,
        scratch,
        signal,
        log,
        dependencies,
        provenanceStampHex,
        textLayerPlan,
        onRecoveryPending,
    );
    collectSourceText(sourceText, textLayerPlan);
    if (textLayerPlan.skippedNonAffine.length > 0) {
        log(
            'debug',
            'Scan cleanup skipped source text on pages without safe affine geometry: ' +
                describePageNumbers(textLayerPlan.skippedNonAffine),
        );
    }
    const [sourceFile, outputFile] = await Promise.all([stat(preparedPdfPath), stat(stagedPdfPath)]);
    if (outputFile.size <= 0) {
        throw new ScanCleanupContractError('PDF assembler produced an empty file');
    }
    const partialRun = request.sourcePageNumbers !== undefined || request.sourcePageRange !== undefined;
    if (!streamingChild && !partialRun && request.options.outputMode === 'auto' && dpiDetails.compactLayeredPageCountComplete === false) {
        throw new ScanCleanupStreamingEvidenceError(
            join(scratch, 'scan-cleanup-representation-report.json'),
            'Automatic scan cleanup could not establish a bounded compact-source budget for the full document; ' +
                'source raster probing was incomplete, so publication was refused',
        );
    }
    const compactSourceBudget = resolveScanCleanupCompactSourceBudget({
        documentPageCount,
        options: request.options,
        rasterByPage: detectedRasterByPage,
        partialRun,
        sourceBytes: sourceFile.size,
    });
    const streamBytesByOutput = new Map<IRenderedCleanupOutputPage, NonNullable<IScanCleanupOutputPageForSummary['streamBytes']>>();
    await Promise.all(
        outputPages.map(async (output) => {
            const [composite, bilevel, background, foregroundMask, foregroundAlpha] = await Promise.all([
                readOptionalFileSize(output.path),
                output.bilevelPath === undefined ? Promise.resolve(undefined) : readOptionalFileSize(output.bilevelPath),
                output.backgroundPath === undefined ? Promise.resolve(undefined) : readOptionalFileSize(output.backgroundPath),
                output.foregroundMaskPath === undefined ? Promise.resolve(undefined) : readOptionalFileSize(output.foregroundMaskPath),
                output.foregroundAlphaPath === undefined ? Promise.resolve(undefined) : readOptionalFileSize(output.foregroundAlphaPath),
            ]);
            streamBytesByOutput.set(output, {
                ...(composite === undefined ? {} : { composite }),
                ...(bilevel === undefined ? {} : { bilevel }),
                ...(background === undefined ? {} : { background }),
                ...(foregroundMask === undefined ? {} : { foregroundMask }),
                ...(foregroundAlpha === undefined ? {} : { foregroundAlpha }),
            });
        }),
    );
    const representationReport = {
        schemaVersion: 1 as const,
        sourceBytes: sourceFile.size,
        outputBytes: outputFile.size,
        outputToSourceByteRatio: outputFile.size / sourceFile.size,
        compactSourceBudget,
        outputMappings,
        pages: outputPages.map((output, outputIndex) =>
            buildScanCleanupRepresentationPage(output, outputIndex, {
                sourceDpi: resolvePageSourceDpi(output.sourcePageNumber),
                sourceRaster: detectedRasterByPage.get(output.sourcePageNumber),
                streamBytes: streamBytesByOutput.get(output),
            }),
        ),
    } satisfies IScanCleanupRepresentationReport;
    await writeFile(join(scratch, 'scan-cleanup-representation-report.json'), JSON.stringify(representationReport, null, 2));
    assertScanCleanupCompactSourceBudget(outputFile.size, compactSourceBudget);
    await validateStagedPdf(paths.qpdfBinary, stagedPdfPath, signal, log, dependencies.runQpdf);
    return summary;
}
