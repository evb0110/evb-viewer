import * as v from 'valibot';
import {
    DesktopEngineHostProtocolError,
    type IDesktopEngineGroupAdapter,
    type IDesktopEngineGroupLaneContext,
    type IDesktopEngineGroupLaneInstance,
} from '@electron/utils/desktopEngineHostProtocol';
import {
    deserializeWorkerFileIdentity,
    PdfImageCombineHostNativeError,
    runPdfImageCombineHostConvertImageStagedOnlyInUtility,
    runPdfImageCombineHostProbeNetpbmInUtility,
    runPdfImageCombineHostStagedOnlyInUtility,
    runPdfImageCombineHostTiffStagedOnlyInUtility,
} from '@node-runtime/pdfImageCombineHostWasmRunner';
import { loadVerifiedWasmModule } from '@node-runtime/verifiedWasmLoader';

const MAX_PATH_LENGTH = 4_096;
const MAX_INPUT_PATHS = 10_000;
const DECIMAL_UINT_PATTERN = /^\d+$/u;

const nonEmptyPathSchema = v.pipe(v.string(), v.minLength(1), v.maxLength(MAX_PATH_LENGTH));
const positiveIntSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const nonNegativeIntSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const finitePositiveNumberSchema = v.pipe(v.number(), v.finite(), v.gtValue(0));

const serializedIdentitySchema = v.strictObject({
    dev: v.pipe(v.string(), v.regex(DECIMAL_UINT_PATTERN)),
    ino: v.pipe(v.string(), v.regex(DECIMAL_UINT_PATTERN)),
    canon: v.nullable(v.pipe(v.string(), v.minLength(1), v.maxLength(MAX_PATH_LENGTH))),
});

const sparseFillerSchema = v.strictObject({
    afterPageSpecs: nonNegativeIntSchema,
    byteLength: nonNegativeIntSchema,
});

const buildPdfRequestSchema = v.strictObject({
    op: v.literal('build-pdf'),
    outputPath: nonEmptyPathSchema,
    stagedOutputPath: nonEmptyPathSchema,
    stagedIdentity: serializedIdentitySchema,
    inputPaths: v.optional(v.pipe(v.array(nonEmptyPathSchema), v.maxLength(MAX_INPUT_PATHS))),
    compactManifestPath: v.optional(nonEmptyPathSchema),
    rotationDegrees: v.optional(v.pipe(v.array(v.pipe(v.number(), v.finite())), v.maxLength(MAX_INPUT_PATHS))),
    defaultDpi: v.optional(finitePositiveNumberSchema),
    maxPages: v.optional(positiveIntSchema),
    maxPixels: v.optional(positiveIntSchema),
    maxBilevelPixels: v.optional(positiveIntSchema),
    maxOutputBytes: v.optional(positiveIntSchema),
    allowLargeOutput: v.optional(v.boolean()),
    maxInputBytes: v.optional(positiveIntSchema),
    preflightMaxInputBytes: v.optional(v.nullable(positiveIntSchema)),
    maxTiffFrames: v.optional(positiveIntSchema),
    maxOpenInputFds: v.optional(positiveIntSchema),
    maxInFlightBytes: v.optional(positiveIntSchema),
    maxExclusivePageBytes: v.optional(v.nullable(positiveIntSchema)),
    provenanceStampHex: v.optional(v.pipe(v.string(), v.maxLength(256))),
    imagePageWidthPoints: v.optional(finitePositiveNumberSchema),
    sparseFiller: v.optional(sparseFillerSchema),
    maxWorkers: v.optional(positiveIntSchema),
    debugDelayPerPageMs: v.optional(nonNegativeIntSchema),
});

const combineTiffRequestSchema = v.strictObject({
    op: v.literal('combine-tiff'),
    inputPaths: v.pipe(v.array(nonEmptyPathSchema), v.minLength(1), v.maxLength(MAX_INPUT_PATHS)),
    outputPath: nonEmptyPathSchema,
    stagedOutputPath: nonEmptyPathSchema,
    stagedIdentity: serializedIdentitySchema,
    dpi: v.optional(finitePositiveNumberSchema),
    maxPages: v.optional(positiveIntSchema),
    maxPixels: v.optional(positiveIntSchema),
    maxInputBytes: v.optional(positiveIntSchema),
    preflightMaxInputBytes: v.optional(v.nullable(positiveIntSchema)),
    maxOpenInputFds: v.optional(positiveIntSchema),
    maxInFlightBytes: v.optional(positiveIntSchema),
    maxExclusivePageBytes: v.optional(v.nullable(positiveIntSchema)),
});

const convertImageRequestSchema = v.strictObject({
    op: v.literal('convert-image'),
    format: v.picklist(['png', 'jpeg', 'tiff-single']),
    inputPath: nonEmptyPathSchema,
    outputPath: nonEmptyPathSchema,
    stagedOutputPath: nonEmptyPathSchema,
    stagedIdentity: serializedIdentitySchema,
    dpi: v.optional(finitePositiveNumberSchema),
    jpegQuality: v.optional(v.pipe(v.number(), v.finite(), v.minValue(1), v.maxValue(100))),
    maxPixels: v.optional(positiveIntSchema),
    maxInputBytes: v.optional(positiveIntSchema),
    preflightMaxInputBytes: v.optional(v.nullable(positiveIntSchema)),
    maxOpenInputFds: v.optional(positiveIntSchema),
    maxInFlightBytes: v.optional(positiveIntSchema),
    maxExclusivePageBytes: v.optional(v.nullable(positiveIntSchema)),
});

const probeNetpbmRequestSchema = v.strictObject({
    op: v.literal('probe-netpbm'),
    inputPath: nonEmptyPathSchema,
    maxPixels: v.optional(positiveIntSchema),
    maxInputBytes: v.optional(v.nullable(positiveIntSchema)),
});

const imageEncodeRequestSchema = v.variant('op', [combineTiffRequestSchema, convertImageRequestSchema, probeNetpbmRequestSchema]);

function formatValibotIssues(issues: readonly v.BaseIssue<unknown>[]): string {
    return issues
        .slice(0, 4)
        .map((issue) => issue.message)
        .join('; ');
}

function serializeNativeErrorReply(error: PdfImageCombineHostNativeError) {
    return {
        type: 'error' as const,
        envelope: {
            code: error.code,
            message: error.message,
        },
        cancelled: error.cancelled,
        ...(error.errnoCode !== undefined ? { errnoCode: error.errnoCode } : {}),
    };
}

/**
 * Utility-process group lane adapter for both `pdf-combine` and `image-encode`
 * families. Compiles/caches `evb-pdf-image-combine-host.wasm` inside the
 * utility process, runs staged-only worker groups, forwards progress, and
 * emits lane exit only after every constituent worker thread has exited.
 */
export const pdfImageCombineHostAdapter: IDesktopEngineGroupAdapter = {
    async startLane(context: IDesktopEngineGroupLaneContext): Promise<IDesktopEngineGroupLaneInstance> {
        const laneKind = context.start.kind;
        if (laneKind !== 'pdf-combine' && laneKind !== 'image-encode') {
            throw new DesktopEngineHostProtocolError(context.family, `pdfImageCombineHostAdapter does not handle lane kind "${laneKind}"`, {
                lane: context.lane,
            });
        }
        if (context.family !== laneKind) {
            throw new DesktopEngineHostProtocolError(
                context.family,
                `Lane kind "${laneKind}" is not permitted for family "${context.family}"`,
                { lane: context.lane },
            );
        }

        const wasm = context.start.wasm;
        if (!wasm || wasm.role !== 'pdf-image-combine-host') {
            throw new DesktopEngineHostProtocolError(
                context.family,
                `Lane kind "${laneKind}" requires verified WASM role "pdf-image-combine-host"`,
                { lane: context.lane },
            );
        }

        const compiled = await loadVerifiedWasmModule({
            role: 'pdf-image-combine-host',
            filePath: wasm.filePath,
            expectedSha256: wasm.expectedSha256,
            expectedFileIdentity: wasm.expectedFileIdentity,
            cache: wasm.cache ?? true,
        });

        const stagedHostWorkerPath = context.resolveWorkerPath('pdf-image-combine-staged-host');
        const prepareWorkerPath = context.resolveWorkerPath('pdf-image-combine-prepare');

        let started = false;
        let terminated = false;
        let cancelled = false;
        let completedNormally = false;
        let activeAbortController: AbortController | null = null;
        let activeRunPromise: Promise<void> | null = null;
        const memberExitProofs: Promise<boolean>[] = [];
        let terminatePromise: Promise<void> | null = null;
        let exitedEmitted = false;

        const emitExitedOnce = (code: number) => {
            if (exitedEmitted) {
                return;
            }
            exitedEmitted = true;
            context.callbacks.emitExited(code);
        };

        const trackTerminationProof = (proof: Promise<boolean>) => {
            memberExitProofs.push(proof);
        };

        context.callbacks.emitReady({ sha256: compiled.sha256 });

        return {
            run(message, options) {
                const requestId = options?.requestId;
                if (terminated) {
                    context.callbacks.emitError(
                        new DesktopEngineHostProtocolError(context.family, 'Cannot run a request on a terminated lane', {
                            lane: context.lane,
                        }),
                        { requestId },
                    );
                    return;
                }
                if (started) {
                    context.callbacks.emitError(
                        new DesktopEngineHostProtocolError(context.family, 'Group lane accepts only one request per lane', {
                            lane: context.lane,
                        }),
                        { requestId },
                    );
                    return;
                }
                started = true;

                const abortController = new AbortController();
                activeAbortController = abortController;
                if (cancelled) {
                    abortController.abort();
                }

                const execute = async () => {
                    if (laneKind === 'pdf-combine') {
                        const parsed = v.safeParse(buildPdfRequestSchema, message);
                        if (!parsed.success) {
                            throw new DesktopEngineHostProtocolError(
                                context.family,
                                `Invalid pdf-combine request: ${formatValibotIssues(parsed.issues)}`,
                                { lane: context.lane },
                            );
                        }
                        const req = parsed.output;
                        const receipt = await runPdfImageCombineHostStagedOnlyInUtility({
                            wasmModule: compiled.module,
                            outputPath: req.outputPath,
                            stagedOutputPath: req.stagedOutputPath,
                            stagedIdentity: deserializeWorkerFileIdentity(req.stagedIdentity),
                            stagedHostWorkerPath,
                            prepareWorkerPath,
                            inputPaths: req.inputPaths,
                            compactManifestPath: req.compactManifestPath,
                            rotationDegrees: req.rotationDegrees,
                            defaultDpi: req.defaultDpi,
                            maxPages: req.maxPages,
                            maxPixels: req.maxPixels,
                            maxBilevelPixels: req.maxBilevelPixels,
                            maxOutputBytes: req.maxOutputBytes,
                            allowLargeOutput: req.allowLargeOutput,
                            maxInputBytes: req.maxInputBytes,
                            preflightMaxInputBytes: req.preflightMaxInputBytes,
                            maxTiffFrames: req.maxTiffFrames,
                            maxOpenInputFds: req.maxOpenInputFds,
                            maxInFlightBytes: req.maxInFlightBytes,
                            maxExclusivePageBytes: req.maxExclusivePageBytes,
                            provenanceStampHex: req.provenanceStampHex,
                            imagePageWidthPoints: req.imagePageWidthPoints,
                            sparseFiller: req.sparseFiller,
                            maxWorkers: req.maxWorkers,
                            debugDelayPerPageMs: req.debugDelayPerPageMs,
                            signal: abortController.signal,
                            onProgress: (progress) => {
                                context.callbacks.emitReply({ type: 'progress', progress }, { requestId, progress: true });
                            },
                            onTerminationProof: trackTerminationProof,
                        });
                        completedNormally = true;
                        context.callbacks.emitReply({ type: 'combine-staged', receipt }, { requestId });
                        return;
                    }

                    const parsed = v.safeParse(imageEncodeRequestSchema, message);
                    if (!parsed.success) {
                        throw new DesktopEngineHostProtocolError(
                            context.family,
                            `Invalid image-encode request: ${formatValibotIssues(parsed.issues)}`,
                            { lane: context.lane },
                        );
                    }
                    const req = parsed.output;
                    if (req.op === 'combine-tiff') {
                        const receipt = await runPdfImageCombineHostTiffStagedOnlyInUtility({
                            wasmModule: compiled.module,
                            inputPaths: req.inputPaths,
                            outputPath: req.outputPath,
                            stagedOutputPath: req.stagedOutputPath,
                            stagedIdentity: deserializeWorkerFileIdentity(req.stagedIdentity),
                            stagedHostWorkerPath,
                            dpi: req.dpi,
                            maxPages: req.maxPages,
                            maxPixels: req.maxPixels,
                            maxInputBytes: req.maxInputBytes,
                            preflightMaxInputBytes: req.preflightMaxInputBytes,
                            maxOpenInputFds: req.maxOpenInputFds,
                            maxInFlightBytes: req.maxInFlightBytes,
                            maxExclusivePageBytes: req.maxExclusivePageBytes,
                            signal: abortController.signal,
                            onProgress: (progress) => {
                                context.callbacks.emitReply({ type: 'progress', progress }, { requestId, progress: true });
                            },
                            onTerminationProof: trackTerminationProof,
                        });
                        completedNormally = true;
                        context.callbacks.emitReply({ type: 'combine-staged', receipt }, { requestId });
                        return;
                    }

                    if (req.op === 'convert-image') {
                        const receipt = await runPdfImageCombineHostConvertImageStagedOnlyInUtility({
                            wasmModule: compiled.module,
                            format: req.format,
                            inputPath: req.inputPath,
                            outputPath: req.outputPath,
                            stagedOutputPath: req.stagedOutputPath,
                            stagedIdentity: deserializeWorkerFileIdentity(req.stagedIdentity),
                            stagedHostWorkerPath,
                            dpi: req.dpi,
                            jpegQuality: req.jpegQuality,
                            maxPixels: req.maxPixels,
                            maxInputBytes: req.maxInputBytes,
                            preflightMaxInputBytes: req.preflightMaxInputBytes,
                            maxOpenInputFds: req.maxOpenInputFds,
                            maxInFlightBytes: req.maxInFlightBytes,
                            maxExclusivePageBytes: req.maxExclusivePageBytes,
                            signal: abortController.signal,
                            onTerminationProof: trackTerminationProof,
                        });
                        completedNormally = true;
                        context.callbacks.emitReply({ type: 'convert-staged', receipt }, { requestId });
                        return;
                    }

                    const result = await runPdfImageCombineHostProbeNetpbmInUtility({
                        wasmModule: compiled.module,
                        inputPath: req.inputPath,
                        stagedHostWorkerPath,
                        maxPixels: req.maxPixels,
                        maxInputBytes: req.maxInputBytes,
                        signal: abortController.signal,
                        onTerminationProof: trackTerminationProof,
                    });
                    completedNormally = true;
                    context.callbacks.emitReply({ type: 'probe-result', result }, { requestId });
                };

                activeRunPromise = execute().catch((error) => {
                    if (terminated) {
                        return;
                    }
                    if (error instanceof PdfImageCombineHostNativeError) {
                        context.callbacks.emitReply(serializeNativeErrorReply(error), { requestId });
                        return;
                    }
                    context.callbacks.emitError(error, { requestId });
                });
            },

            cancel() {
                cancelled = true;
                activeAbortController?.abort();
            },

            terminate() {
                if (terminatePromise) {
                    return terminatePromise;
                }
                terminated = true;
                cancelled = true;
                activeAbortController?.abort();
                terminatePromise = (async () => {
                    try {
                        if (activeRunPromise) {
                            await activeRunPromise;
                        }
                        if (memberExitProofs.length > 0) {
                            await Promise.allSettled(memberExitProofs);
                        }
                    } finally {
                        emitExitedOnce(completedNormally ? 0 : 1);
                    }
                })();
                return terminatePromise;
            },
        };
    },
};
