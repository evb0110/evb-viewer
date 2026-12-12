import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import { join } from 'node:path';
import * as v from 'valibot';
import { NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';
import { PDF_COMBINE_MAX_OUTPUT_BYTES } from '@contracts/pdfCombineOutputPolicy';
import {
    decodeHostBuildPdfResponse,
    decodeHostConvertImageResponse,
    decodeHostNetpbmProbeResponse,
} from '@contracts/pdfImageCombineHostAbi';
import type { TPdfImageCombineProgress } from '@contracts/pdfImageCombineProgress';
import { getAppTempDir } from '@electron/utils/appTempDir';
import {
    openDesktopEngineLane,
    type IDesktopEngineLane,
    type IOpenDesktopEngineLaneOptions,
} from '@electron/utils/desktopEngineHostClient';
import {
    DesktopEngineHostExitError,
    isDesktopEngineHostError,
    type IDesktopEngineLaneStartDescriptor,
} from '@electron/utils/desktopEngineHostProtocol';
import { attachUnprovenTerminationMarker } from '@electron/utils/nativeTerminationProof';
import {
    deserializeWorkerFileIdentity,
    discardOwnedStagedOutput,
    PdfImageCombineHostNativeError,
    prepareExclusiveStagedOutput,
    resolvePdfImageCombineHostWasmPath,
    sameWorkerFileIdentity,
    serializeWorkerFileIdentity,
    validateAndPublishStagedOutput,
    type IHostCombineResult,
    type IHostConvertImageResult,
    type IHostNetpbmProbeResult,
    type IHostWasmConvertImageWorkerOptions,
    type IHostWasmProbeNetpbmWorkerOptions,
    type IHostWasmTiffWorkerOptions,
    type IHostWasmWorkerRunOptions,
    type IWorkerFileIdentity,
} from '@node-runtime/pdfImageCombineHostWasmRunner';
import { isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';

export type TPdfImageCombineEngineFamily = 'pdf-combine' | 'image-encode';

export type TPdfImageCombineOpenLane = (
    family: TPdfImageCombineEngineFamily,
    start: IDesktopEngineLaneStartDescriptor,
    options?: IOpenDesktopEngineLaneOptions,
) => IDesktopEngineLane;

let openLaneOverrideForTests: TPdfImageCombineOpenLane | null = null;

/** Test-only seam to inject a fake hosted utility lane without adding any production fallback. */
export function setPdfImageCombineOpenLaneForTests(openLane: TPdfImageCombineOpenLane | null): void {
    openLaneOverrideForTests = openLane;
}

function openCombineOrEncodeLane(family: TPdfImageCombineEngineFamily, wasmPath: string, signal?: AbortSignal): IDesktopEngineLane {
    const start: IDesktopEngineLaneStartDescriptor = {
        kind: family,
        wasm: {
            role: 'pdf-image-combine-host',
            filePath: wasmPath,
        },
    };
    const options: IOpenDesktopEngineLaneOptions | undefined = signal ? { signal } : undefined;
    if (openLaneOverrideForTests) {
        return openLaneOverrideForTests(family, start, options);
    }
    return openDesktopEngineLane(family, start, options);
}

function createAbortError(message: string): PdfImageCombineHostNativeError {
    const error = new PdfImageCombineHostNativeError('io', message, true);
    error.name = 'AbortError';
    return error;
}

const DECIMAL_UINT_PATTERN = /^\d+$/u;
const MAX_PATH_LENGTH = 4_096;

const serializedIdentitySchema = v.strictObject({
    dev: v.pipe(v.string(), v.regex(DECIMAL_UINT_PATTERN)),
    ino: v.pipe(v.string(), v.regex(DECIMAL_UINT_PATTERN)),
    canon: v.nullable(v.pipe(v.string(), v.minLength(1), v.maxLength(MAX_PATH_LENGTH))),
});

const stagedMetricsSchema = v.strictObject({
    wasmLinearMemoryHighWaterBytes: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    wasmLinearMemoryEndBytes: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    elapsedMs: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    workerCount: v.optional(v.pipe(v.number(), v.safeInteger(), v.minValue(1))),
});

const progressPayloadSchema = v.strictObject({
    processed: v.pipe(v.number(), v.finite(), v.minValue(0)),
    total: v.pipe(v.number(), v.finite(), v.minValue(0)),
    percent: v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(100)),
    elapsedMs: v.pipe(v.number(), v.finite(), v.minValue(0)),
    estimatedRemainingMs: v.nullable(v.pipe(v.number(), v.finite(), v.minValue(0))),
});

const stagedReceiptEnvelopeSchema = v.strictObject({
    stagedOutputPath: v.pipe(v.string(), v.minLength(1), v.maxLength(MAX_PATH_LENGTH)),
    stagedIdentity: serializedIdentitySchema,
    result: v.unknown(),
    metrics: stagedMetricsSchema,
});

const nativeErrorReplySchema = v.strictObject({
    type: v.literal('error'),
    envelope: NATIVE_ERROR_ENVELOPE_SCHEMA,
    cancelled: v.boolean(),
    errnoCode: v.optional(v.string()),
});

interface IStagedTempFile {
    filePath: string;
    identity: IWorkerFileIdentity;
}

function readFsConstants(): typeof fs.constants {
    const constants = (fs as { constants?: typeof fs.constants }).constants;
    if (!constants) {
        throw new Error('node:fs constants are unavailable');
    }
    return constants;
}

function writePrivateManifestFile(lines: readonly string[]): IStagedTempFile {
    const filePath = join(getAppTempDir(), `.evb-combine-manifest-${process.pid}-${randomUUID()}.tsv`);
    const fsConstants = readFsConstants();
    const noFollow = typeof fsConstants.O_NOFOLLOW === 'number' ? fsConstants.O_NOFOLLOW : 0;
    const flags = fsConstants.O_CREAT | fsConstants.O_EXCL | fsConstants.O_RDWR | noFollow;
    const content = Buffer.from(`${lines.join('\n')}\n`, 'utf8');
    let fd: number | null = null;
    let created = false;
    let writtenOk = false;
    try {
        fd = fs.openSync(filePath, flags, 0o600);
        created = true;
        const st = fs.fstatSync(fd, { bigint: true });
        let offset = 0;
        while (offset < content.byteLength) {
            const written = fs.writeSync(fd, content, offset, content.byteLength - offset);
            if (written <= 0) {
                throw new PdfImageCombineHostNativeError('io', 'Short write while staging compact combine manifest');
            }
            offset += written;
        }
        writtenOk = true;
        return {
            filePath,
            identity: { dev: st.dev, ino: st.ino, canon: filePath },
        };
    } catch (error) {
        if (error instanceof PdfImageCombineHostNativeError) {
            throw error;
        }
        throw new PdfImageCombineHostNativeError('io', error instanceof Error ? error.message : String(error));
    } finally {
        if (fd !== null) {
            try {
                fs.closeSync(fd);
            } catch {
                // Ignore close failure on unwind.
            }
        }
        if (created && !writtenOk) {
            try {
                fs.unlinkSync(filePath);
            } catch {
                // Ignore unlink failure on unwind.
            }
        }
    }
}

interface IHostedLaneRunOutcome {
    reply?: unknown;
    error?: unknown;
}

function isRecord(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null;
}

function normalizeHostedError(error: unknown, fallbackCancelledMessage: string, aborted: boolean): Error {
    if (aborted && !isDesktopEngineHostError(error) && !(error instanceof PdfImageCombineHostNativeError && error.cancelled)) {
        return createAbortError(fallbackCancelledMessage);
    }
    if (
        error instanceof PdfImageCombineHostNativeError ||
        isDesktopEngineHostError(error) ||
        isWasmIntegrityError(error) ||
        error instanceof Error
    ) {
        return error;
    }
    return new PdfImageCombineHostNativeError('native-failure', String(error));
}

async function runHostedLane<T>(params: {
    family: TPdfImageCombineEngineFamily;
    wasmPath: string;
    wireRequest: Record<string, unknown>;
    cancelMessage: string;
    signal?: AbortSignal | undefined;
    onProgress?: ((progress: TPdfImageCombineProgress) => void) | undefined;
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
    preparedStage?: { stagedOutputPath: string; stagedIdentity: IWorkerFileIdentity } | undefined;
    stagedManifest?: IStagedTempFile | undefined;
    handleReply: (reply: unknown) => Promise<T> | T;
}): Promise<T> {
    let published = false;
    const cleanupUnpublishedFiles = () => {
        if (!published && params.preparedStage) {
            discardOwnedStagedOutput(params.preparedStage.stagedOutputPath, params.preparedStage.stagedIdentity);
        }
        if (params.stagedManifest) {
            discardOwnedStagedOutput(params.stagedManifest.filePath, params.stagedManifest.identity);
        }
    };

    let lane: IDesktopEngineLane;
    try {
        lane = openCombineOrEncodeLane(params.family, params.wasmPath, params.signal);
    } catch (error) {
        cleanupUnpublishedFiles();
        throw error;
    }

    const terminationProof = lane.exitProof.then(
        () => true,
        () => true,
    );
    params.onTerminationProof?.(terminationProof);

    let abortRequested = false;
    let outcomeSettled = false;
    let terminatePromise: Promise<boolean> | null = null;
    let unprovenTerminationError: unknown = null;
    let laneError: Error | undefined;
    let laneExitCode: number | undefined;
    const runDeferred = Promise.withResolvers<IHostedLaneRunOutcome>();

    const ensureLaneTerminated = (): Promise<boolean> => {
        terminatePromise ??= lane.terminate().then(
            async () => {
                const exitCode = await lane.exitProof;
                laneExitCode ??= exitCode;
                return true;
            },
            (error) => {
                unprovenTerminationError ??= error;
                return false;
            },
        );
        return terminatePromise;
    };

    const settleOutcome = (outcome: IHostedLaneRunOutcome) => {
        if (outcomeSettled) {
            return;
        }
        outcomeSettled = true;
        runDeferred.resolve(outcome);
    };

    const onAbort = () => {
        abortRequested = true;
        try {
            lane.cancel({ requestId: 1, reason: 'aborted' });
        } catch {
            // Lane may already be exiting.
        }
        settleOutcome({ error: createAbortError(params.cancelMessage) });
        void ensureLaneTerminated();
    };

    const onMessage = (message: unknown) => {
        if (!isRecord(message)) {
            return;
        }
        if (message.type === 'progress') {
            if (params.onProgress) {
                const parsedProgress = v.safeParse(progressPayloadSchema, message.progress);
                if (parsedProgress.success) {
                    try {
                        params.onProgress(parsedProgress.output);
                    } catch (error) {
                        settleOutcome({ error });
                        try {
                            lane.cancel({ requestId: 1, reason: 'progress-callback-error' });
                        } catch {
                            // Ignore cancel failure while shutting down.
                        }
                        void ensureLaneTerminated();
                    }
                }
            }
            return;
        }
        if (message.type === 'error') {
            const parsedErr = v.safeParse(nativeErrorReplySchema, message);
            if (parsedErr.success) {
                const { envelope, cancelled, errnoCode } = parsedErr.output;
                const nativeError = new PdfImageCombineHostNativeError(envelope.code, envelope.message, cancelled, errnoCode);
                if (cancelled) {
                    nativeError.name = 'AbortError';
                }
                settleOutcome({ error: nativeError });
            } else {
                settleOutcome({
                    error: new PdfImageCombineHostNativeError('native-failure', 'Invalid native error reply from utility host'),
                });
            }
            return;
        }
        settleOutcome({ reply: message });
    };

    const onError = (error: Error) => {
        laneError ??= error;
        settleOutcome({ error });
    };

    const onExit = (code: number) => {
        laneExitCode ??= code;
        if (lane.failure !== undefined) {
            laneError ??= lane.failure;
        }
        settleOutcome({
            error:
                lane.failure ??
                new DesktopEngineHostExitError({
                    family: params.family,
                    generation: 1,
                    pid: undefined,
                    exitCode: code,
                    lanes: 1,
                }),
        });
    };

    lane.on('message', onMessage);
    lane.on('error', onError);
    lane.on('exit', onExit);
    params.signal?.addEventListener('abort', onAbort, { once: true });

    try {
        try {
            await lane.ready;
        } catch (readyError) {
            settleOutcome({ error: readyError });
        }

        if (!outcomeSettled) {
            if (abortRequested || params.signal?.aborted) {
                onAbort();
            } else {
                try {
                    lane.postMessage(params.wireRequest, { requestId: 1 });
                } catch (postError) {
                    settleOutcome({ error: postError });
                }
            }
        }

        const outcome = await runDeferred.promise;
        const exitProven = await ensureLaneTerminated();
        const hostFailure =
            lane.failure ??
            laneError ??
            (outcome.error === undefined && laneExitCode !== undefined && laneExitCode !== 0
                ? new DesktopEngineHostExitError({
                      family: params.family,
                      generation: 1,
                      pid: undefined,
                      exitCode: laneExitCode,
                      lanes: 1,
                  })
                : undefined);

        if (!exitProven) {
            void lane.exitProof.then(cleanupUnpublishedFiles, cleanupUnpublishedFiles);
            const detail = unprovenTerminationError instanceof Error ? unprovenTerminationError.message : String(unprovenTerminationError);
            const failureSource = hostFailure ?? outcome.error;
            const baseError =
                failureSource !== undefined
                    ? normalizeHostedError(failureSource, params.cancelMessage, abortRequested || Boolean(params.signal?.aborted))
                    : new PdfImageCombineHostNativeError('native-failure', `Utility host termination could not be proven: ${detail}`);
            throw attachUnprovenTerminationMarker(baseError, detail);
        }

        if (abortRequested || params.signal?.aborted) {
            if (hostFailure !== undefined && isDesktopEngineHostError(hostFailure)) {
                throw hostFailure;
            }
            if (outcome.error !== undefined && isDesktopEngineHostError(outcome.error)) {
                throw outcome.error;
            }
            throw createAbortError(params.cancelMessage);
        }

        if (outcome.error !== undefined) {
            throw normalizeHostedError(outcome.error, params.cancelMessage, false);
        }

        if (hostFailure !== undefined) {
            throw normalizeHostedError(hostFailure, params.cancelMessage, false);
        }

        const result = await params.handleReply(outcome.reply);
        published = true;
        cleanupUnpublishedFiles();
        return result;
    } catch (error) {
        const exitProven = await ensureLaneTerminated();
        if (exitProven) {
            cleanupUnpublishedFiles();
            throw error;
        }
        void lane.exitProof.then(cleanupUnpublishedFiles, cleanupUnpublishedFiles);
        const detail = unprovenTerminationError instanceof Error ? unprovenTerminationError.message : String(unprovenTerminationError);
        throw attachUnprovenTerminationMarker(error, detail);
    } finally {
        params.signal?.removeEventListener('abort', onAbort);
        lane.off('message', onMessage);
        lane.off('error', onError);
        lane.off('exit', onExit);
    }
}

function assertValidStagedReceipt(rawReceipt: unknown, expectedStage: { stagedOutputPath: string; stagedIdentity: IWorkerFileIdentity }) {
    const parsed = v.safeParse(stagedReceiptEnvelopeSchema, rawReceipt);
    if (!parsed.success) {
        throw new PdfImageCombineHostNativeError('native-failure', 'Invalid staged receipt received from utility host');
    }
    const receipt = parsed.output;
    if (receipt.stagedOutputPath !== expectedStage.stagedOutputPath) {
        throw new PdfImageCombineHostNativeError('native-failure', 'Utility host receipt path does not match owned staged output');
    }
    const reportedIdentity = deserializeWorkerFileIdentity(receipt.stagedIdentity);
    if (!sameWorkerFileIdentity(reportedIdentity, expectedStage.stagedIdentity)) {
        throw new PdfImageCombineHostNativeError('native-failure', 'Utility host receipt identity does not match owned staged output');
    }
    return receipt;
}

/**
 * Runs PDF image combine on the dedicated `pdf-combine` utility-process family.
 * Main owns exclusive staging, receipt/identity verification, atomic publication,
 * and post-exit-proof cleanup.
 */
export async function runPdfImageCombineHostInWorker(options: IHostWasmWorkerRunOptions): Promise<IHostCombineResult> {
    if (options.signal?.aborted) {
        throw createAbortError('PDF image combine worker aborted before start');
    }

    if (!options.compactManifestPath) {
        if (options.compactManifestLines) {
            const nonEmpty = options.compactManifestLines.some((line) => line.trim().length > 0);
            if (!nonEmpty) {
                throw new PdfImageCombineHostNativeError('invalid-request', 'At least one compact manifest line is required');
            }
        } else {
            const inputPaths = options.inputPaths ?? [];
            if (inputPaths.length === 0) {
                throw new PdfImageCombineHostNativeError('invalid-request', 'At least one image input is required');
            }
            if (options.rotationDegrees !== undefined && options.rotationDegrees.length !== inputPaths.length) {
                throw new PdfImageCombineHostNativeError('invalid-request', 'Image transform list must contain one value per input');
            }
        }
    }

    const wasmPath = resolvePdfImageCombineHostWasmPath({ overridePath: options.wasmPath });
    const preparedStage = prepareExclusiveStagedOutput(options.outputPath, options.stagedOutputPath);
    let stagedManifest: IStagedTempFile | undefined;
    let compactManifestPath = options.compactManifestPath;

    if (!compactManifestPath && options.compactManifestLines) {
        try {
            stagedManifest = writePrivateManifestFile(options.compactManifestLines);
            compactManifestPath = stagedManifest.filePath;
        } catch (error) {
            discardOwnedStagedOutput(preparedStage.stagedOutputPath, preparedStage.stagedIdentity);
            throw error;
        }
    }

    const effectiveMaxOutputBytes =
        options.allowLargeOutput === false
            ? Math.min(options.maxOutputBytes ?? PDF_COMBINE_MAX_OUTPUT_BYTES, PDF_COMBINE_MAX_OUTPUT_BYTES)
            : options.maxOutputBytes;

    const wireRequest: Record<string, unknown> = {
        op: 'build-pdf',
        outputPath: options.outputPath,
        stagedOutputPath: preparedStage.stagedOutputPath,
        stagedIdentity: serializeWorkerFileIdentity(preparedStage.stagedIdentity),
        ...(compactManifestPath !== undefined ? { compactManifestPath } : { inputPaths: [...(options.inputPaths ?? [])] }),
        ...(options.rotationDegrees !== undefined ? { rotationDegrees: [...options.rotationDegrees] } : {}),
        ...(options.defaultDpi !== undefined ? { defaultDpi: options.defaultDpi } : {}),
        ...(options.maxPages !== undefined ? { maxPages: options.maxPages } : {}),
        ...(options.maxPixels !== undefined ? { maxPixels: options.maxPixels } : {}),
        ...(options.maxBilevelPixels !== undefined ? { maxBilevelPixels: options.maxBilevelPixels } : {}),
        ...(options.maxOutputBytes !== undefined ? { maxOutputBytes: options.maxOutputBytes } : {}),
        ...(options.allowLargeOutput !== undefined ? { allowLargeOutput: options.allowLargeOutput } : {}),
        ...(options.maxInputBytes !== undefined ? { maxInputBytes: options.maxInputBytes } : {}),
        ...(options.preflightMaxInputBytes !== undefined ? { preflightMaxInputBytes: options.preflightMaxInputBytes } : {}),
        ...(options.maxTiffFrames !== undefined ? { maxTiffFrames: options.maxTiffFrames } : {}),
        ...(options.maxOpenInputFds !== undefined ? { maxOpenInputFds: options.maxOpenInputFds } : {}),
        ...(options.maxInFlightBytes !== undefined ? { maxInFlightBytes: options.maxInFlightBytes } : {}),
        ...(options.maxExclusivePageBytes !== undefined ? { maxExclusivePageBytes: options.maxExclusivePageBytes } : {}),
        ...(options.provenanceStampHex !== undefined ? { provenanceStampHex: options.provenanceStampHex } : {}),
        ...(options.imagePageWidthPoints !== undefined ? { imagePageWidthPoints: options.imagePageWidthPoints } : {}),
        ...(options.sparseFiller !== undefined ? { sparseFiller: options.sparseFiller } : {}),
        ...(options.maxWorkers !== undefined ? { maxWorkers: options.maxWorkers } : {}),
        ...(options.debugDelayPerPageMs !== undefined ? { debugDelayPerPageMs: options.debugDelayPerPageMs } : {}),
    };

    return runHostedLane({
        family: 'pdf-combine',
        wasmPath,
        wireRequest,
        cancelMessage: 'PDF image combine was cancelled',
        signal: options.signal,
        onProgress: options.onProgress,
        onTerminationProof: options.onTerminationProof,
        preparedStage,
        stagedManifest,
        handleReply: async (reply) => {
            if (!isRecord(reply) || reply.type !== 'combine-staged') {
                throw new PdfImageCombineHostNativeError('native-failure', 'Unexpected reply from pdf-combine utility host');
            }
            const receipt = assertValidStagedReceipt(reply.receipt, preparedStage);
            const result = decodeHostBuildPdfResponse(receipt.result);
            const publishedStats = await validateAndPublishStagedOutput({
                outputPath: options.outputPath,
                stagedOutputPath: preparedStage.stagedOutputPath,
                expectedIdentity: preparedStage.stagedIdentity,
                expectedBytesWritten: result.bytesWritten,
                maxOutputBytes: effectiveMaxOutputBytes,
                signal: options.signal,
                cancelMessage: 'PDF image combine was cancelled',
            });
            return {
                ...result,
                ...receipt.metrics,
                outputPath: options.outputPath,
                logicalOutputBytes: publishedStats.logicalOutputBytes,
                allocatedOutputDiskBytes: publishedStats.allocatedOutputDiskBytes,
                workerCount: receipt.metrics.workerCount ?? 1,
            };
        },
    });
}

/**
 * Runs multi-page TIFF combine on the dedicated `image-encode` utility-process family.
 */
export async function runPdfImageCombineHostTiffInWorker(options: IHostWasmTiffWorkerOptions): Promise<IHostCombineResult> {
    if (options.signal?.aborted) {
        throw createAbortError('TIFF combine worker aborted before start');
    }
    if (options.inputPaths.length === 0) {
        throw new PdfImageCombineHostNativeError('invalid-request', 'No pages available for TIFF export');
    }

    const wasmPath = resolvePdfImageCombineHostWasmPath({ overridePath: options.wasmPath });
    const preparedStage = prepareExclusiveStagedOutput(options.outputPath, options.stagedOutputPath);

    const wireRequest: Record<string, unknown> = {
        op: 'combine-tiff',
        inputPaths: [...options.inputPaths],
        outputPath: options.outputPath,
        stagedOutputPath: preparedStage.stagedOutputPath,
        stagedIdentity: serializeWorkerFileIdentity(preparedStage.stagedIdentity),
        ...(options.dpi !== undefined ? { dpi: options.dpi } : {}),
        ...(options.maxPages !== undefined ? { maxPages: options.maxPages } : {}),
        ...(options.maxPixels !== undefined ? { maxPixels: options.maxPixels } : {}),
        ...(options.maxInputBytes !== undefined ? { maxInputBytes: options.maxInputBytes } : {}),
        ...(options.preflightMaxInputBytes !== undefined ? { preflightMaxInputBytes: options.preflightMaxInputBytes } : {}),
        ...(options.maxOpenInputFds !== undefined ? { maxOpenInputFds: options.maxOpenInputFds } : {}),
        ...(options.maxInFlightBytes !== undefined ? { maxInFlightBytes: options.maxInFlightBytes } : {}),
        ...(options.maxExclusivePageBytes !== undefined ? { maxExclusivePageBytes: options.maxExclusivePageBytes } : {}),
    };

    return runHostedLane({
        family: 'image-encode',
        wasmPath,
        wireRequest,
        cancelMessage: 'TIFF combine was cancelled',
        signal: options.signal,
        onProgress: options.onProgress,
        onTerminationProof: options.onTerminationProof,
        preparedStage,
        handleReply: async (reply) => {
            if (!isRecord(reply) || reply.type !== 'combine-staged') {
                throw new PdfImageCombineHostNativeError('native-failure', 'Unexpected reply from image-encode utility host');
            }
            const receipt = assertValidStagedReceipt(reply.receipt, preparedStage);
            const result = decodeHostBuildPdfResponse(receipt.result);
            const publishedStats = await validateAndPublishStagedOutput({
                outputPath: options.outputPath,
                stagedOutputPath: preparedStage.stagedOutputPath,
                expectedIdentity: preparedStage.stagedIdentity,
                expectedBytesWritten: result.bytesWritten,
                signal: options.signal,
                cancelMessage: 'TIFF combine was cancelled',
            });
            return {
                ...result,
                ...receipt.metrics,
                outputPath: options.outputPath,
                logicalOutputBytes: publishedStats.logicalOutputBytes,
                allocatedOutputDiskBytes: publishedStats.allocatedOutputDiskBytes,
                workerCount: receipt.metrics.workerCount ?? 1,
            };
        },
    });
}

/**
 * Runs single-image conversion (PNG/JPEG/single-page TIFF) on the dedicated
 * `image-encode` utility-process family.
 */
export async function runPdfImageCombineHostConvertImageInWorker(
    options: IHostWasmConvertImageWorkerOptions,
): Promise<IHostConvertImageResult> {
    if (options.signal?.aborted) {
        throw createAbortError('Image convert worker aborted before start');
    }
    if (!options.inputPath) {
        throw new PdfImageCombineHostNativeError('invalid-request', 'An input image path is required');
    }

    const wasmPath = resolvePdfImageCombineHostWasmPath({ overridePath: options.wasmPath });
    const preparedStage = prepareExclusiveStagedOutput(options.outputPath, options.stagedOutputPath);

    const wireRequest: Record<string, unknown> = {
        op: 'convert-image',
        format: options.format,
        inputPath: options.inputPath,
        outputPath: options.outputPath,
        stagedOutputPath: preparedStage.stagedOutputPath,
        stagedIdentity: serializeWorkerFileIdentity(preparedStage.stagedIdentity),
        ...(options.dpi !== undefined ? { dpi: options.dpi } : {}),
        ...(options.jpegQuality !== undefined ? { jpegQuality: options.jpegQuality } : {}),
        ...(options.maxPixels !== undefined ? { maxPixels: options.maxPixels } : {}),
        ...(options.maxInputBytes !== undefined ? { maxInputBytes: options.maxInputBytes } : {}),
        ...(options.preflightMaxInputBytes !== undefined ? { preflightMaxInputBytes: options.preflightMaxInputBytes } : {}),
        ...(options.maxOpenInputFds !== undefined ? { maxOpenInputFds: options.maxOpenInputFds } : {}),
        ...(options.maxInFlightBytes !== undefined ? { maxInFlightBytes: options.maxInFlightBytes } : {}),
        ...(options.maxExclusivePageBytes !== undefined ? { maxExclusivePageBytes: options.maxExclusivePageBytes } : {}),
    };

    return runHostedLane({
        family: 'image-encode',
        wasmPath,
        wireRequest,
        cancelMessage: 'Image conversion was cancelled',
        signal: options.signal,
        onTerminationProof: options.onTerminationProof,
        preparedStage,
        handleReply: async (reply) => {
            if (!isRecord(reply) || reply.type !== 'convert-staged') {
                throw new PdfImageCombineHostNativeError('native-failure', 'Unexpected reply from image-encode utility host');
            }
            const receipt = assertValidStagedReceipt(reply.receipt, preparedStage);
            const result = decodeHostConvertImageResponse(receipt.result);
            const publishedStats = await validateAndPublishStagedOutput({
                outputPath: options.outputPath,
                stagedOutputPath: preparedStage.stagedOutputPath,
                expectedIdentity: preparedStage.stagedIdentity,
                expectedBytesWritten: result.bytesWritten,
                signal: options.signal,
                cancelMessage: 'Image conversion was cancelled',
            });
            return {
                ...result,
                ...receipt.metrics,
                outputPath: options.outputPath,
                logicalOutputBytes: publishedStats.logicalOutputBytes,
                allocatedOutputDiskBytes: publishedStats.allocatedOutputDiskBytes,
            };
        },
    });
}

/**
 * Runs Netpbm probing on the dedicated `image-encode` utility-process family.
 */
export async function runPdfImageCombineHostProbeNetpbmInWorker(
    options: IHostWasmProbeNetpbmWorkerOptions,
): Promise<IHostNetpbmProbeResult> {
    if (options.signal?.aborted) {
        throw createAbortError('Netpbm probe worker aborted before start');
    }

    const wasmPath = resolvePdfImageCombineHostWasmPath({ overridePath: options.wasmPath });
    const wireRequest: Record<string, unknown> = {
        op: 'probe-netpbm',
        inputPath: options.inputPath,
        ...(options.maxPixels !== undefined ? { maxPixels: options.maxPixels } : {}),
        ...(options.maxInputBytes !== undefined ? { maxInputBytes: options.maxInputBytes } : {}),
    };

    return runHostedLane({
        family: 'image-encode',
        wasmPath,
        wireRequest,
        cancelMessage: 'Netpbm probe was cancelled',
        signal: options.signal,
        onTerminationProof: options.onTerminationProof,
        handleReply: (reply) => {
            if (!isRecord(reply) || reply.type !== 'probe-result') {
                throw new PdfImageCombineHostNativeError('native-failure', 'Unexpected reply from image-encode utility host');
            }
            return decodeHostNetpbmProbeResponse(reply.result);
        },
    });
}
