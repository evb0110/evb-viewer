import { chmod, mkdir, mkdtemp, rm } from 'node:fs/promises';
import { join } from 'node:path';
import type {
    IRenderPdfPageTilePpmInstructions,
    IScanCleanupRasterInstructions,
    TDesktopPageOpsRequest,
} from '@contracts/desktopPdfPageOps';
import { hasNativeErrorCode, type TNativeErrorCode } from '@contracts/nativeErrors';
import { PDF_VIEWER_SLICE_MAX_BYTES } from '@contracts/pdfPageImage';
import { PDF_RASTER_LIMIT_PRESETS, type IPdfRasterBox, type TPdfRasterQuarterRotation } from '@contracts/pdfRasterJob';
import { isErrnoException } from '@contracts/runtimeGuards';
import { isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import { computePnmByteLength } from '@ocr-core/ppmRaster';
import { isFinitePositivePdfBox, isPdfRasterWithinLimits, resolvePdfRasterDimensions } from '@pdf-core/popplerPageGeometry';
import type {
    IOcrHostRasterBatchResult,
    IRenderOcrPagesWithPdfRasterHostInput,
    TOcrHostRasterTarget,
    IOcrHostRasterRenderedPage,
    IOcrHostRasterPageFailure,
} from '@electron/features/ocr/pipeline/popplerStage';
import { allocateScanCleanupSessionId } from '@evb/scan-cleanup/core/sourceDpiDetection';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public';
import {
    resolvePageOpsWasmResources,
    runDesktopPageOpsWasm,
    type IRunDesktopPageOpsWasmOptions,
} from '@electron/native-tools/pdfPageOpsWorkerClient';
import { PdfDerivedViewError } from '@electron/pdf/pdfDerivedView';
import {
    assertPdfRasterScratchSpaceAvailable,
    estimatePdfRasterScratchBytes,
    PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
    PdfRasterHostError,
    verifyStagedNetpbmFile,
} from '@electron/pdf/pdfRasterHost';
import {
    chainJobBrokerRunContext,
    getActiveJobBrokerLease,
    type IJobBrokerRunContext,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import { isAbortError } from '@electron/utils/abort';
import { isDesktopEngineHostError } from '@electron/utils/desktopEngineHostProtocol';
import { getErrorMessage } from '@electron/utils/error';
import { isSameFileIdentity, readFileIdentity, type IFileIdentity } from '@electron/utils/fileIdentity';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

const PPM_RGB_CHANNELS = 3;
const OCR_RUST_RASTER_MAX_RESPONSE_BYTES = 64 * 1024;
const OCR_RUST_RASTER_SESSION_CLOSE_TIMEOUT_MS = 5_000;
const OCR_RUST_TILE_MAX_CONCURRENCY = 4;
/**
 * Native PageOps errors that apply to the whole document rather than a single
 * page, so remaining batch targets skip Op 48 and fall back to the isolated raster host.
 */
const BATCH_DECLINE_NATIVE_ERROR_CODES: ReadonlySet<TNativeErrorCode> = new Set([
    'encrypted',
    'needs-password',
    'corrupt-xref',
    'no-pages',
]);

export function formatOcrRasterTooLargeMessage(widthPx: number, heightPx: number): string {
    return `OCR raster ${widthPx}x${heightPx} exceeds limits (${PDF_RASTER_LIMIT_PRESETS.ocr.maxPixels} pixels, ${PDF_RASTER_LIMIT_PRESETS.ocr.maxDimensionPx} px max dimension)`;
}

interface IRustOcrBatch extends IOcrHostRasterBatchResult {
    fallbackTargets: TOcrHostRasterTarget[];
    retainedBytes: number;
    pinnedSourceWitness?: IFileIdentity;
}

type TEvaluatedTarget =
    | {
          kind: 'eligible';
          target: TOcrHostRasterTarget;
          pageNumber: number;
          dpi: number;
          box: IPdfRasterBox;
          rotation: TPdfRasterQuarterRotation;
          userUnit: number;
          renderBox: 'cropBox' | 'mediaBox';
          tileRenderBox: 'view' | 'media';
          widthPx: number;
          heightPx: number;
          expectedBytes: number;
          eligibleForOp48: boolean;
          eligibleForTile: boolean;
      }
    | {
          kind: 'refuse';
          target: TOcrHostRasterTarget;
          pageNumber: number;
          code: 'RASTER_TOO_LARGE';
          message: string;
      }
    | {
          kind: 'fallback';
          target: TOcrHostRasterTarget;
      };

function isQuarterRotation(rotation: number): rotation is TPdfRasterQuarterRotation {
    return rotation === 0 || rotation === 90 || rotation === 180 || rotation === 270;
}

function evaluateRustOcrTarget(target: TOcrHostRasterTarget, useWorkerTileRaster: boolean): TEvaluatedTarget {
    if (target.kind !== 'render') {
        return { kind: 'fallback', target };
    }
    const { hostPlan, pageNumber } = target;
    if (
        !Number.isSafeInteger(pageNumber) ||
        pageNumber < 1 ||
        !Number.isFinite(hostPlan.dpi) ||
        hostPlan.dpi <= 0 ||
        !isQuarterRotation(hostPlan.rotation) ||
        !Number.isFinite(hostPlan.userUnit) ||
        hostPlan.userUnit <= 0 ||
        !isFinitePositivePdfBox(hostPlan.box.xPoints, hostPlan.box.yPoints, hostPlan.box.widthPoints, hostPlan.box.heightPoints)
    ) {
        return { kind: 'fallback', target };
    }
    const dims = resolvePdfRasterDimensions(
        {
            widthPoints: hostPlan.box.widthPoints,
            heightPoints: hostPlan.box.heightPoints,
            rotation: hostPlan.rotation,
            userUnit: hostPlan.userUnit,
        },
        hostPlan.dpi,
    );
    if (dims.widthPx !== hostPlan.widthPx || dims.heightPx !== hostPlan.heightPx) {
        return { kind: 'fallback', target };
    }
    if (!isPdfRasterWithinLimits(dims.widthPx, dims.heightPx, PDF_RASTER_LIMIT_PRESETS.ocr)) {
        return {
            kind: 'refuse',
            target,
            pageNumber,
            code: 'RASTER_TOO_LARGE',
            message: formatOcrRasterTooLargeMessage(dims.widthPx, dims.heightPx),
        };
    }
    const eligibleForOp48 = hostPlan.userUnit === 1;
    const eligibleForTile = useWorkerTileRaster;
    if (!eligibleForOp48 && !eligibleForTile) {
        return { kind: 'fallback', target };
    }
    const layout = computePnmByteLength(dims.widthPx, dims.heightPx, PPM_RGB_CHANNELS);
    return {
        kind: 'eligible',
        target,
        pageNumber,
        dpi: hostPlan.dpi,
        box: hostPlan.box,
        rotation: hostPlan.rotation,
        userUnit: hostPlan.userUnit,
        renderBox: hostPlan.requiresRemoveCrop ? 'mediaBox' : 'cropBox',
        tileRenderBox: hostPlan.requiresRemoveCrop ? 'media' : 'view',
        widthPx: dims.widthPx,
        heightPx: dims.heightPx,
        expectedBytes: layout.totalBytes,
        eligibleForOp48,
        eligibleForTile,
    };
}

function isSourceReplacedError(error: unknown): boolean {
    if (error instanceof PdfRasterHostError) {
        return error.code === 'SOURCE_REPLACED';
    }
    if (error instanceof PdfDerivedViewError) {
        return error.code === 'SOURCE_REPLACED';
    }
    return false;
}

function isDiskSpaceError(error: unknown): boolean {
    if (isErrnoException(error) && (error.code === 'ENOSPC' || error.code === 'EDQUOT')) {
        return true;
    }
    return hasNativeErrorCode(error) && error.code === 'io' && /\b(?:ENOSPC|EDQUOT)\b/u.test(getErrorMessage(error));
}

function shouldDeclineRemainingBatch(error: unknown): boolean {
    if (hasNativeErrorCode(error) && BATCH_DECLINE_NATIVE_ERROR_CODES.has(error.code)) {
        return true;
    }
    return isWasmIntegrityError(error) || isDesktopEngineHostError(error) || error instanceof TypeError;
}

async function createPrivateRustStageDir(scratchRoot: string): Promise<string> {
    await mkdir(scratchRoot, { recursive: true });
    const dir = await mkdtemp(join(scratchRoot, 'ocr-rust-raster-'));
    if (process.platform !== 'win32') {
        await chmod(dir, 0o700);
    }
    return dir;
}

/**
 * Attempts to render eligible OCR targets via range-backed Rust `pdf-page-ops`
 * Op 48 (`renderScanCleanupRasterFile`) before launching the isolated raster host.
 *
 * Accepts only `compatibility === 'exact'` outputs with verified P6 headers,
 * exact planned dimensions, annotations enabled (`includeAnnotations: true`),
 * matching box/rotation, and immutable source witness. Unsupported or
 * non-exact pages are returned in `fallbackTargets` for the isolated raster host.
 */
export async function renderOcrPagesWithRust(input: IRenderOcrPagesWithPdfRasterHostInput, timeoutMs: number): Promise<IRustOcrBatch> {
    input.signal.throwIfAborted();
    const useWorkerTileRaster = input.useWorkerTileRaster ?? input.openRasterJob === undefined;
    const evaluated = input.targets.map((target) => evaluateRustOcrTarget(target, useWorkerTileRaster));
    const renderedPages: IOcrHostRasterRenderedPage[] = [];
    const failedPages: IOcrHostRasterPageFailure[] = [];
    const fallbackTargets: TOcrHostRasterTarget[] = [];

    const eligibleCount = evaluated.filter((entry) => entry.kind === 'eligible').length;
    const eligibleOp48Count = evaluated.filter((entry) => entry.kind === 'eligible' && entry.eligibleForOp48).length;
    const pageOpsWasmPath = input.pageOpsWasmPath === undefined ? resolveNativePageOpsPath() : input.pageOpsWasmPath;

    if (eligibleCount === 0 || pageOpsWasmPath === null || pageOpsWasmPath === undefined) {
        for (const entry of evaluated) {
            if (entry.kind === 'refuse') {
                failedPages.push({
                    pageNumber: entry.pageNumber,
                    code: entry.code,
                    message: entry.message,
                });
            } else {
                fallbackTargets.push(entry.target);
            }
        }
        return {
            renderedPages,
            failedPages,
            fallbackTargets,
            retainedBytes: 0,
        };
    }

    const usesDerivedView =
        input.derivedView != null && input.targets.some((target) => target.kind === 'render' && target.hostPlan.requiresRemoveCrop);
    const effectiveSourcePath = usesDerivedView ? input.derivedView!.path : input.sourcePdfPath;
    let pinnedSourceWitness: IFileIdentity | null = input.expectedSourceWitness ?? null;

    const assertSourceCurrent = async (stage: 'open' | 'range'): Promise<void> => {
        input.signal.throwIfAborted();
        if (usesDerivedView) {
            try {
                await input.derivedView!.assertCurrent();
            } catch (error) {
                if (error instanceof PdfDerivedViewError && error.code === 'SOURCE_REPLACED') {
                    throw new PdfRasterHostError(stage, 'SOURCE_REPLACED', error.message, { cause: error });
                }
                throw error;
            }
            return;
        }
        const observed = await readFileIdentity(effectiveSourcePath);
        input.signal.throwIfAborted();
        if (observed === null) {
            throw new PdfRasterHostError(stage, 'SOURCE_REPLACED', `PDF source does not exist: ${effectiveSourcePath}`);
        }
        if (pinnedSourceWitness === null) {
            pinnedSourceWitness = observed;
        } else if (!isSameFileIdentity(observed, pinnedSourceWitness)) {
            throw new PdfRasterHostError(
                stage,
                'SOURCE_REPLACED',
                stage === 'open'
                    ? 'PDF source witness does not match pinned revision'
                    : 'PDF source was modified or replaced during rasterization',
            );
        }
    };

    const runPageOps = input.runPageOps ?? runDesktopPageOpsWasm;
    const maxScratchBytes = input.maxScratchBytes ?? PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES;
    const sessionId = eligibleOp48Count > 1 ? allocateScanCleanupSessionId() : undefined;
    let openedSession = false;
    let terminationUnproven = false;
    let rustStagedDir: string | undefined;
    let retainedBytes = 0;
    let primaryError: unknown;
    let hasPrimaryError = false;

    try {
        await assertSourceCurrent('open');
        rustStagedDir = await createPrivateRustStageDir(input.scratchRoot);
        const stagedDir = rustStagedDir;
        let batchDeclined = false;
        let tileBatchDeclined = false;
        let stopBatchOnDiskSpace = false;

        type TSlotOutcome =
            | { kind: 'rendered'; page: IOcrHostRasterRenderedPage; usedTile: boolean }
            | { kind: 'failed'; failure: IOcrHostRasterPageFailure }
            | { kind: 'fallback'; target: TOcrHostRasterTarget }
            | { kind: 'skipped' };

        const activeEnclosingLease = getActiveJobBrokerLease(input.brokerRun);

        const renderEligibleEntry = async (
            entry: Extract<TEvaluatedTarget, { kind: 'eligible' }>,
            index: number,
            callSignal: AbortSignal,
            useSessionId: boolean,
        ): Promise<TSlotOutcome> => {
            const outputPath = join(stagedDir, `page-${entry.pageNumber}-seq${index + 1}.ppm`);

            let pageProof: Promise<boolean> | undefined;
            const trackProof: TTerminationProofSink = (proof) => {
                pageProof = proof;
                if (usesDerivedView) {
                    try {
                        input.derivedView!.trackConsumerTerminationProof(proof);
                    } catch {
                        // Derived view may already be disposing on abort/error unwind.
                    }
                }
            };

            let keepOutput = false;
            let usedTile = false;
            let pageUnproven = false;
            let pageDiskFullFailure: IOcrHostRasterPageFailure | null = null;
            let renderedPage: IOcrHostRasterRenderedPage | null = null;
            let tryTileFallback = entry.eligibleForTile && !tileBatchDeclined;

            try {
                if (entry.eligibleForOp48 && !batchDeclined) {
                    const instructions: IScanCleanupRasterInstructions = {
                        pageNumber: entry.pageNumber,
                        dpi: entry.dpi,
                        renderBox: entry.renderBox,
                        includeAnnotations: true,
                        nativeSamplesOnly: true,
                        maxPixels: PDF_RASTER_LIMIT_PRESETS.ocr.maxPixels,
                    };
                    const request: TDesktopPageOpsRequest<'renderScanCleanupRaster'> = {
                        kind: 'renderScanCleanupRaster',
                        inputPath: effectiveSourcePath,
                        outputPath,
                        instructions,
                        ...(useSessionId && sessionId !== undefined ? { sessionId } : {}),
                    };
                    const pageOpsResources = resolvePageOpsWasmResources(request);
                    if (
                        activeEnclosingLease !== undefined &&
                        pageOpsResources.estimatedResidentBytes > activeEnclosingLease.resources.estimatedResidentBytes
                    ) {
                        input.log('debug', 'Rust Op 48 OCR raster declined because enclosing JobBroker lease budget is too small', {
                            pageNumber: entry.pageNumber,
                            requiredResidentBytes: pageOpsResources.estimatedResidentBytes,
                            leaseResidentBytes: activeEnclosingLease.resources.estimatedResidentBytes,
                        });
                    } else {
                        const executeOp48 = async (brokerRun?: IJobBrokerRunContext) => {
                            const chainedBrokerRun = chainJobBrokerRunContext(brokerRun, trackProof);
                            const runOptions: IRunDesktopPageOpsWasmOptions = {
                                timeoutMs,
                                maxResponseBytes: OCR_RUST_RASTER_MAX_RESPONSE_BYTES,
                                commandLabel: `evb-pdf-page-ops(ocr-rust-raster,page=${String(entry.pageNumber)},dpi=${String(entry.dpi)})`,
                                signal: callSignal,
                                ...(chainedBrokerRun !== undefined ? { brokerRun: chainedBrokerRun } : { onTerminationProof: trackProof }),
                            };
                            if (useSessionId && sessionId !== undefined) {
                                openedSession = true;
                            }
                            return await runPageOps(pageOpsWasmPath, request, runOptions);
                        };

                        try {
                            const op48Result =
                                input.brokerRun !== undefined
                                    ? await executeOp48(input.brokerRun)
                                    : input.broker !== undefined
                                      ? await input.broker.run(
                                            {
                                                ownerId: input.brokerOwnerId,
                                                kind: 'pdf-page-ops',
                                                priority: 'user',
                                                admissionClass: 'leaf',
                                                memoryAdmissionTimeoutMs: null,
                                                resources: pageOpsResources,
                                                signal: callSignal,
                                            },
                                            (brokerRun) => executeOp48(brokerRun),
                                        )
                                      : await executeOp48();

                            callSignal.throwIfAborted();
                            await assertSourceCurrent('range');

                            const { report } = op48Result;
                            if (
                                op48Result.written &&
                                report.format === 'ppm' &&
                                report.status === 'rendered' &&
                                report.compatibility === 'exact' &&
                                report.width === entry.widthPx &&
                                report.height === entry.heightPx &&
                                report.byteLength === entry.expectedBytes
                            ) {
                                try {
                                    await verifyStagedNetpbmFile(outputPath, {
                                        width: entry.widthPx,
                                        height: entry.heightPx,
                                        channels: PPM_RGB_CHANNELS,
                                    });
                                    keepOutput = true;
                                    renderedPage = {
                                        pageNumber: entry.pageNumber,
                                        outputPath,
                                        bytes: entry.expectedBytes,
                                        width: entry.widthPx,
                                        height: entry.heightPx,
                                    };
                                } catch (verifyError) {
                                    input.log('debug', 'Rust Op 48 OCR raster failed P6 verification', {
                                        pageNumber: entry.pageNumber,
                                        reason: getErrorMessage(verifyError),
                                    });
                                }
                            } else {
                                input.log('debug', 'Rust Op 48 OCR raster declined page', {
                                    pageNumber: entry.pageNumber,
                                    reason: report.status === 'unsupported' ? report.reason : 'incompatible raster',
                                });
                            }
                        } catch (pageError) {
                            if (getUnprovenNativeTerminationDetail(pageError) !== undefined) {
                                terminationUnproven = true;
                                pageUnproven = true;
                                void pageProof?.then((proven) =>
                                    proven ? rm(outputPath, { force: true }).catch(() => undefined) : undefined,
                                );
                                throw pageError;
                            }
                            if (callSignal.aborted || isAbortError(pageError) || isSourceReplacedError(pageError)) {
                                throw pageError;
                            }
                            // Re-check source immutability so mid-read source replacement stays fatal even if PageOps surfaced I/O or parse failure.
                            await assertSourceCurrent('range');

                            if (isDiskSpaceError(pageError)) {
                                const message = getErrorMessage(pageError);
                                input.log('warn', 'Rust Op 48 OCR raster failed due to disk space', {
                                    pageNumber: entry.pageNumber,
                                    code: 'SCRATCH_BUDGET_EXCEEDED',
                                    reason: message,
                                });
                                pageDiskFullFailure = {
                                    pageNumber: entry.pageNumber,
                                    code: 'SCRATCH_BUDGET_EXCEEDED',
                                    message,
                                };
                                stopBatchOnDiskSpace = true;
                                tryTileFallback = false;
                            } else {
                                input.log('debug', 'Rust Op 48 OCR raster failed page', {
                                    pageNumber: entry.pageNumber,
                                    reason: getErrorMessage(pageError),
                                });
                                if (shouldDeclineRemainingBatch(pageError)) {
                                    batchDeclined = true;
                                    tryTileFallback = false;
                                }
                            }
                        }
                    }
                }

                if (!keepOutput && pageDiskFullFailure === null && tryTileFallback && !tileBatchDeclined) {
                    // Remove any declined Op 48 output before writing the tiled P6 file exclusively.
                    await rm(outputPath, { force: true }).catch(() => undefined);
                    const tileInstructions: IRenderPdfPageTilePpmInstructions = {
                        pageNumber: entry.pageNumber,
                        dpi: entry.dpi,
                        box: entry.box,
                        rotation: entry.rotation,
                        userUnit: entry.userUnit,
                        widthPx: entry.widthPx,
                        heightPx: entry.heightPx,
                        renderBox: entry.tileRenderBox,
                        intent: 'display',
                        layerPolicy: 'intent-usage',
                        maxPixels: PDF_RASTER_LIMIT_PRESETS.ocr.maxPixels,
                        maxDimensionPx: PDF_RASTER_LIMIT_PRESETS.ocr.maxDimensionPx,
                    };
                    const tileRequest: TDesktopPageOpsRequest<'renderPdfPageTilePpm'> = {
                        kind: 'renderPdfPageTilePpm',
                        inputPath: effectiveSourcePath,
                        outputPath,
                        instructions: tileInstructions,
                    };
                    const tileResources = resolvePageOpsWasmResources(tileRequest);
                    if (
                        activeEnclosingLease !== undefined &&
                        tileResources.estimatedResidentBytes > activeEnclosingLease.resources.estimatedResidentBytes
                    ) {
                        input.log('debug', 'Rust tile OCR raster declined because enclosing JobBroker lease budget is too small', {
                            pageNumber: entry.pageNumber,
                            requiredResidentBytes: tileResources.estimatedResidentBytes,
                            leaseResidentBytes: activeEnclosingLease.resources.estimatedResidentBytes,
                        });
                    } else {
                        const executeTileOp = async (brokerRun?: IJobBrokerRunContext) => {
                            const chainedBrokerRun = chainJobBrokerRunContext(brokerRun, trackProof);
                            const runOptions: IRunDesktopPageOpsWasmOptions = {
                                timeoutMs,
                                maxResponseBytes: PDF_VIEWER_SLICE_MAX_BYTES,
                                commandLabel: `evb-pdf-page-ops(ocr-rust-tile-ppm,page=${String(entry.pageNumber)},dpi=${String(entry.dpi)})`,
                                signal: callSignal,
                                ...(chainedBrokerRun !== undefined ? { brokerRun: chainedBrokerRun } : { onTerminationProof: trackProof }),
                            };
                            return await runPageOps(pageOpsWasmPath, tileRequest, runOptions);
                        };

                        try {
                            const tileResult =
                                input.brokerRun !== undefined
                                    ? await executeTileOp(input.brokerRun)
                                    : input.broker !== undefined
                                      ? await input.broker.run(
                                            {
                                                ownerId: input.brokerOwnerId,
                                                kind: 'pdf-page-ops',
                                                priority: 'user',
                                                admissionClass: 'leaf',
                                                memoryAdmissionTimeoutMs: null,
                                                resources: tileResources,
                                                signal: callSignal,
                                            },
                                            (brokerRun) => executeTileOp(brokerRun),
                                        )
                                      : await executeTileOp();

                            callSignal.throwIfAborted();
                            await assertSourceCurrent('range');

                            if (
                                tileResult.written &&
                                tileResult.width === entry.widthPx &&
                                tileResult.height === entry.heightPx &&
                                tileResult.byteLength === entry.expectedBytes
                            ) {
                                try {
                                    await verifyStagedNetpbmFile(outputPath, {
                                        width: entry.widthPx,
                                        height: entry.heightPx,
                                        channels: PPM_RGB_CHANNELS,
                                    });
                                    keepOutput = true;
                                    usedTile = true;
                                    renderedPage = {
                                        pageNumber: entry.pageNumber,
                                        outputPath,
                                        bytes: entry.expectedBytes,
                                        width: entry.widthPx,
                                        height: entry.heightPx,
                                    };
                                } catch (verifyError) {
                                    input.log('debug', 'Rust tile OCR raster failed P6 verification; falling back to PDF raster host', {
                                        pageNumber: entry.pageNumber,
                                        reason: getErrorMessage(verifyError),
                                    });
                                }
                            } else {
                                input.log(
                                    'debug',
                                    'Rust tile OCR raster returned incompatible dimensions; falling back to PDF raster host',
                                    {
                                        pageNumber: entry.pageNumber,
                                    },
                                );
                            }
                        } catch (tileError) {
                            if (getUnprovenNativeTerminationDetail(tileError) !== undefined) {
                                terminationUnproven = true;
                                pageUnproven = true;
                                void pageProof?.then((proven) =>
                                    proven ? rm(outputPath, { force: true }).catch(() => undefined) : undefined,
                                );
                                throw tileError;
                            }
                            if (callSignal.aborted || isAbortError(tileError) || isSourceReplacedError(tileError)) {
                                throw tileError;
                            }
                            await assertSourceCurrent('range');

                            if (isDiskSpaceError(tileError)) {
                                const message = getErrorMessage(tileError);
                                input.log('warn', 'Rust tile OCR raster failed due to disk space', {
                                    pageNumber: entry.pageNumber,
                                    code: 'SCRATCH_BUDGET_EXCEEDED',
                                    reason: message,
                                });
                                pageDiskFullFailure = {
                                    pageNumber: entry.pageNumber,
                                    code: 'SCRATCH_BUDGET_EXCEEDED',
                                    message,
                                };
                                stopBatchOnDiskSpace = true;
                            } else {
                                input.log('debug', 'Rust tile OCR raster failed page; falling back to PDF raster host', {
                                    pageNumber: entry.pageNumber,
                                    reason: getErrorMessage(tileError),
                                });
                                if (shouldDeclineRemainingBatch(tileError)) {
                                    tileBatchDeclined = true;
                                }
                            }
                        }
                    }
                }

                if (renderedPage !== null) {
                    return { kind: 'rendered', page: renderedPage, usedTile };
                }
                if (pageDiskFullFailure !== null) {
                    return { kind: 'failed', failure: pageDiskFullFailure };
                }
                return { kind: 'fallback', target: entry.target };
            } finally {
                if (!keepOutput && !pageUnproven) {
                    await rm(outputPath, { force: true }).catch(() => undefined);
                }
            }
        };

        let parallelStartIndex = evaluated.length;

        for (let index = 0; index < evaluated.length; index += 1) {
            input.signal.throwIfAborted();
            const entry = evaluated[index]!;
            if (entry.kind === 'refuse') {
                failedPages.push({
                    pageNumber: entry.pageNumber,
                    code: entry.code,
                    message: entry.message,
                });
                continue;
            }
            if (entry.kind === 'fallback' || batchDeclined) {
                fallbackTargets.push(entry.target);
                continue;
            }

            const requiredScratch = estimatePdfRasterScratchBytes(entry.expectedBytes, retainedBytes);
            try {
                await assertPdfRasterScratchSpaceAvailable(stagedDir, requiredScratch, maxScratchBytes);
            } catch (scratchError) {
                if (scratchError instanceof PdfRasterHostError && scratchError.code === 'SCRATCH_BUDGET_EXCEEDED') {
                    input.log('warn', 'OCR page failed scratch budget before Rust raster', {
                        pageNumber: entry.pageNumber,
                        code: scratchError.code,
                        reason: scratchError.message,
                    });
                    failedPages.push({
                        pageNumber: entry.pageNumber,
                        code: scratchError.code,
                        message: scratchError.message,
                    });
                    continue;
                }
                throw scratchError;
            }

            const outcome = await renderEligibleEntry(entry, index, input.signal, true);
            if (outcome.kind === 'rendered') {
                retainedBytes += outcome.page.bytes;
                renderedPages.push(outcome.page);
                // Once the first page proves in-worker tile rasterization works and no enclosing
                // single-page lease constrains concurrency, fan out the remaining pages across
                // PageOps worker lanes so multi-page batches do not stall behind sequential renders.
                if (
                    outcome.usedTile &&
                    input.brokerRun === undefined &&
                    !batchDeclined &&
                    !tileBatchDeclined &&
                    !stopBatchOnDiskSpace &&
                    index + 1 < evaluated.length
                ) {
                    parallelStartIndex = index + 1;
                    break;
                }
            } else if (outcome.kind === 'failed') {
                failedPages.push(outcome.failure);
            } else if (outcome.kind === 'fallback') {
                fallbackTargets.push(outcome.target);
            }

            if (stopBatchOnDiskSpace) {
                break;
            }
        }

        if (parallelStartIndex < evaluated.length && !stopBatchOnDiskSpace) {
            const remainingIndices: number[] = [];
            const outcomes = new Map<number, TSlotOutcome>();
            for (let index = parallelStartIndex; index < evaluated.length; index += 1) {
                const entry = evaluated[index]!;
                if (entry.kind === 'refuse') {
                    outcomes.set(index, {
                        kind: 'failed',
                        failure: {
                            pageNumber: entry.pageNumber,
                            code: entry.code,
                            message: entry.message,
                        },
                    });
                } else if (entry.kind === 'fallback') {
                    outcomes.set(index, { kind: 'fallback', target: entry.target });
                } else {
                    remainingIndices.push(index);
                }
            }

            if (remainingIndices.length > 0) {
                const batchAbort = new AbortController();
                const batchSignal = AbortSignal.any([input.signal, batchAbort.signal]);
                let fatalBatchError: unknown;
                let hasFatalBatchError = false;
                let inFlightBytes = 0;
                const scratchWaiters: Array<() => void> = [];
                const wakeScratchWaiters = () => {
                    while (scratchWaiters.length > 0) {
                        scratchWaiters.shift()?.();
                    }
                };
                batchSignal.addEventListener('abort', wakeScratchWaiters, { once: true });
                let cursor = 0;
                const workerCount = Math.min(OCR_RUST_TILE_MAX_CONCURRENCY, remainingIndices.length);

                const workerLoop = async () => {
                    while (true) {
                        if (hasFatalBatchError || batchSignal.aborted || stopBatchOnDiskSpace) {
                            return;
                        }
                        const pos = cursor;
                        if (pos >= remainingIndices.length) {
                            return;
                        }
                        cursor += 1;
                        const index = remainingIndices[pos]!;
                        const entry = evaluated[index] as Extract<TEvaluatedTarget, { kind: 'eligible' }>;

                        if (batchDeclined) {
                            outcomes.set(index, { kind: 'fallback', target: entry.target });
                            continue;
                        }

                        // Wait for in-flight siblings if combined scratch would exceed maxScratchBytes,
                        // so concurrent renders never falsely trigger a scratch failure that sequential would pass.
                        while (
                            inFlightBytes > 0 &&
                            estimatePdfRasterScratchBytes(inFlightBytes + entry.expectedBytes, retainedBytes) > maxScratchBytes &&
                            !hasFatalBatchError &&
                            !batchSignal.aborted &&
                            !stopBatchOnDiskSpace
                        ) {
                            await new Promise<void>((resolveWait) => {
                                scratchWaiters.push(resolveWait);
                            });
                        }
                        if (hasFatalBatchError || batchSignal.aborted || stopBatchOnDiskSpace) {
                            return;
                        }

                        inFlightBytes += entry.expectedBytes;
                        try {
                            const requiredScratch = estimatePdfRasterScratchBytes(inFlightBytes, retainedBytes);
                            try {
                                await assertPdfRasterScratchSpaceAvailable(stagedDir, requiredScratch, maxScratchBytes);
                            } catch (scratchError) {
                                if (scratchError instanceof PdfRasterHostError && scratchError.code === 'SCRATCH_BUDGET_EXCEEDED') {
                                    input.log('warn', 'OCR page failed scratch budget before Rust raster', {
                                        pageNumber: entry.pageNumber,
                                        code: scratchError.code,
                                        reason: scratchError.message,
                                    });
                                    outcomes.set(index, {
                                        kind: 'failed',
                                        failure: {
                                            pageNumber: entry.pageNumber,
                                            code: scratchError.code,
                                            message: scratchError.message,
                                        },
                                    });
                                    continue;
                                }
                                throw scratchError;
                            }

                            const outcome = await renderEligibleEntry(entry, index, batchSignal, false);
                            outcomes.set(index, outcome);
                            if (outcome.kind === 'rendered') {
                                retainedBytes += outcome.page.bytes;
                            }
                        } catch (workerError) {
                            const unproven = getUnprovenNativeTerminationDetail(workerError) !== undefined;
                            if (!hasFatalBatchError || unproven) {
                                fatalBatchError = workerError;
                                hasFatalBatchError = true;
                            }
                            batchAbort.abort(workerError);
                            wakeScratchWaiters();
                            return;
                        } finally {
                            inFlightBytes -= entry.expectedBytes;
                            wakeScratchWaiters();
                        }
                    }
                };

                try {
                    await Promise.allSettled(Array.from({ length: workerCount }, () => workerLoop()));
                } finally {
                    batchSignal.removeEventListener('abort', wakeScratchWaiters);
                }

                if (hasFatalBatchError) {
                    throw fatalBatchError;
                }
                input.signal.throwIfAborted();

                for (let index = parallelStartIndex; index < evaluated.length; index += 1) {
                    const outcome = outcomes.get(index);
                    if (outcome === undefined || outcome.kind === 'skipped') {
                        continue;
                    }
                    if (outcome.kind === 'rendered') {
                        renderedPages.push(outcome.page);
                    } else if (outcome.kind === 'failed') {
                        failedPages.push(outcome.failure);
                    } else {
                        fallbackTargets.push(outcome.target);
                    }
                }
            }
        }
    } catch (error) {
        primaryError = error;
        hasPrimaryError = true;
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            terminationUnproven = true;
        }
    } finally {
        if (sessionId !== undefined && openedSession && !terminationUnproven) {
            const trackCloseProof: TTerminationProofSink | undefined = usesDerivedView
                ? (proof) => {
                      try {
                          input.derivedView!.trackConsumerTerminationProof(proof);
                      } catch {
                          // Derived view may already be disposing on abort/error unwind.
                      }
                  }
                : undefined;
            const closeBrokerRun = chainJobBrokerRunContext(input.brokerRun, trackCloseProof);
            try {
                await runPageOps(
                    pageOpsWasmPath,
                    { kind: 'closeScanCleanupSession', sessionId },
                    {
                        timeoutMs: OCR_RUST_RASTER_SESSION_CLOSE_TIMEOUT_MS,
                        commandLabel: 'evb-pdf-page-ops(ocr-rust-raster:close)',
                        ...(closeBrokerRun !== undefined
                            ? { brokerRun: closeBrokerRun }
                            : trackCloseProof === undefined
                              ? {}
                              : { onTerminationProof: trackCloseProof }),
                    },
                );
            } catch (closeError) {
                if (getUnprovenNativeTerminationDetail(closeError) !== undefined) {
                    terminationUnproven = true;
                    if (!hasPrimaryError) {
                        primaryError = closeError;
                        hasPrimaryError = true;
                    }
                }
            }
        }

        if (rustStagedDir !== undefined && !terminationUnproven && (hasPrimaryError || renderedPages.length === 0)) {
            await rm(rustStagedDir, { recursive: true, force: true }).catch(() => undefined);
            rustStagedDir = undefined;
        }
    }

    if (hasPrimaryError) {
        throw primaryError;
    }

    const pinnedWitnessField = !usesDerivedView && pinnedSourceWitness !== null ? { pinnedSourceWitness } : {};

    if (renderedPages.length === 0 || rustStagedDir === undefined) {
        return {
            renderedPages: [],
            failedPages,
            fallbackTargets,
            retainedBytes: 0,
            ...pinnedWitnessField,
        };
    }

    const dirToClean = rustStagedDir;
    return {
        renderedPages,
        failedPages,
        fallbackTargets,
        retainedBytes,
        ...pinnedWitnessField,
        stagedDir: dirToClean,
        cleanupStagedOutputs: async () => {
            await rm(dirToClean, { recursive: true, force: true });
        },
    };
}
