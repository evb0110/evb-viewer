import { chmod, mkdir, mkdtemp, rm } from 'node:fs/promises';
import { join } from 'node:path';
import type { IScanCleanupRasterInstructions, TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import { hasNativeErrorCode, type TNativeErrorCode } from '@contracts/nativeErrors';
import { PDF_RASTER_LIMIT_PRESETS, type TPdfRasterQuarterRotation } from '@contracts/pdfRasterJob';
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
          renderBox: 'cropBox' | 'mediaBox';
          widthPx: number;
          heightPx: number;
          expectedBytes: number;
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

function evaluateRustOcrTarget(target: TOcrHostRasterTarget): TEvaluatedTarget {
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
    if (hostPlan.userUnit !== 1) {
        return { kind: 'fallback', target };
    }
    const layout = computePnmByteLength(dims.widthPx, dims.heightPx, PPM_RGB_CHANNELS);
    return {
        kind: 'eligible',
        target,
        pageNumber,
        dpi: hostPlan.dpi,
        renderBox: hostPlan.requiresRemoveCrop ? 'mediaBox' : 'cropBox',
        widthPx: dims.widthPx,
        heightPx: dims.heightPx,
        expectedBytes: layout.totalBytes,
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
    const evaluated = input.targets.map(evaluateRustOcrTarget);
    const renderedPages: IOcrHostRasterRenderedPage[] = [];
    const failedPages: IOcrHostRasterPageFailure[] = [];
    const fallbackTargets: TOcrHostRasterTarget[] = [];

    const eligibleCount = evaluated.filter((entry) => entry.kind === 'eligible').length;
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
    const sessionId = eligibleCount > 1 ? allocateScanCleanupSessionId() : undefined;
    let openedSession = false;
    let terminationUnproven = false;
    let rustStagedDir: string | undefined;
    let retainedBytes = 0;
    let primaryError: unknown;
    let hasPrimaryError = false;

    try {
        await assertSourceCurrent('open');
        rustStagedDir = await createPrivateRustStageDir(input.scratchRoot);
        let batchDeclined = false;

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
                await assertPdfRasterScratchSpaceAvailable(rustStagedDir, requiredScratch, maxScratchBytes);
            } catch (scratchError) {
                if (scratchError instanceof PdfRasterHostError && scratchError.code === 'SCRATCH_BUDGET_EXCEEDED') {
                    input.log('warn', 'OCR page failed scratch budget before Rust Op 48 raster', {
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

            const outputPath = join(rustStagedDir, `page-${entry.pageNumber}-seq${index + 1}.ppm`);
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
                ...(sessionId === undefined ? {} : { sessionId }),
            };
            const pageOpsResources = resolvePageOpsWasmResources(request);
            const activeEnclosingLease = getActiveJobBrokerLease(input.brokerRun);
            if (
                activeEnclosingLease !== undefined &&
                pageOpsResources.estimatedResidentBytes > activeEnclosingLease.resources.estimatedResidentBytes
            ) {
                input.log('debug', 'Rust OCR raster declined because enclosing JobBroker lease budget is too small', {
                    pageNumber: entry.pageNumber,
                    requiredResidentBytes: pageOpsResources.estimatedResidentBytes,
                    leaseResidentBytes: activeEnclosingLease.resources.estimatedResidentBytes,
                });
                fallbackTargets.push(entry.target);
                continue;
            }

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

            const executePageOp = async (brokerRun?: IJobBrokerRunContext) => {
                const chainedBrokerRun = chainJobBrokerRunContext(brokerRun, trackProof);
                const runOptions: IRunDesktopPageOpsWasmOptions = {
                    timeoutMs,
                    maxResponseBytes: OCR_RUST_RASTER_MAX_RESPONSE_BYTES,
                    commandLabel: `evb-pdf-page-ops(ocr-rust-raster,page=${String(entry.pageNumber)},dpi=${String(entry.dpi)})`,
                    signal: input.signal,
                    ...(chainedBrokerRun !== undefined ? { brokerRun: chainedBrokerRun } : { onTerminationProof: trackProof }),
                };
                if (sessionId !== undefined) {
                    openedSession = true;
                }
                return await runPageOps(pageOpsWasmPath, request, runOptions);
            };

            let keepOutput = false;
            let pageUnproven = false;
            try {
                const op48Result =
                    input.brokerRun !== undefined
                        ? await executePageOp(input.brokerRun)
                        : input.broker !== undefined
                          ? await input.broker.run(
                                {
                                    ownerId: input.brokerOwnerId,
                                    kind: 'pdf-page-ops',
                                    priority: 'user',
                                    admissionClass: 'leaf',
                                    memoryAdmissionTimeoutMs: null,
                                    resources: pageOpsResources,
                                    signal: input.signal,
                                },
                                (brokerRun) => executePageOp(brokerRun),
                            )
                          : await executePageOp();

                input.signal.throwIfAborted();
                await assertSourceCurrent('range');

                const { report } = op48Result;
                if (
                    !op48Result.written ||
                    report.format !== 'ppm' ||
                    report.status !== 'rendered' ||
                    report.compatibility !== 'exact' ||
                    report.width !== entry.widthPx ||
                    report.height !== entry.heightPx ||
                    report.byteLength !== entry.expectedBytes
                ) {
                    input.log('debug', 'Rust Op 48 OCR raster declined page; falling back to PDF raster host', {
                        pageNumber: entry.pageNumber,
                        reason: report.status === 'unsupported' ? report.reason : 'incompatible raster',
                    });
                    fallbackTargets.push(entry.target);
                    continue;
                }

                try {
                    await verifyStagedNetpbmFile(outputPath, {
                        width: entry.widthPx,
                        height: entry.heightPx,
                        channels: PPM_RGB_CHANNELS,
                    });
                } catch (verifyError) {
                    input.log('debug', 'Rust Op 48 OCR raster failed P6 verification; falling back to PDF raster host', {
                        pageNumber: entry.pageNumber,
                        reason: getErrorMessage(verifyError),
                    });
                    fallbackTargets.push(entry.target);
                    continue;
                }

                keepOutput = true;
                retainedBytes += entry.expectedBytes;
                renderedPages.push({
                    pageNumber: entry.pageNumber,
                    outputPath,
                    bytes: entry.expectedBytes,
                    width: entry.widthPx,
                    height: entry.heightPx,
                });
            } catch (pageError) {
                if (getUnprovenNativeTerminationDetail(pageError) !== undefined) {
                    terminationUnproven = true;
                    pageUnproven = true;
                    void pageProof?.then((proven) => (proven ? rm(outputPath, { force: true }).catch(() => undefined) : undefined));
                    throw pageError;
                }
                if (input.signal.aborted || isAbortError(pageError) || isSourceReplacedError(pageError)) {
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
                    failedPages.push({
                        pageNumber: entry.pageNumber,
                        code: 'SCRATCH_BUDGET_EXCEEDED',
                        message,
                    });
                    // Stop here so the caller preserves verified earlier pages and remaps remaining targets.
                    break;
                }

                input.log('debug', 'Rust Op 48 OCR raster failed page; falling back to PDF raster host', {
                    pageNumber: entry.pageNumber,
                    reason: getErrorMessage(pageError),
                });
                fallbackTargets.push(entry.target);
                if (shouldDeclineRemainingBatch(pageError)) {
                    batchDeclined = true;
                }
            } finally {
                if (!keepOutput && !pageUnproven) {
                    await rm(outputPath, { force: true }).catch(() => undefined);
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
