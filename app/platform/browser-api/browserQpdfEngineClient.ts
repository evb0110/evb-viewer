import {
    BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND,
    BROWSER_QPDF_ENGINE_ERROR_CODES,
    BROWSER_QPDF_ENGINE_REVISION,
    BROWSER_QPDF_FILE_RUN_RESULT_SCHEMA,
    BROWSER_QPDF_MAX_INPUT_BYTES,
    BROWSER_QPDF_OPTIMIZE_COMMAND,
    BROWSER_QPDF_RUN_RESULT_SCHEMA,
    type IBrowserQpdfFileRunResult,
    type IBrowserQpdfInterleaveRun,
    type IBrowserQpdfNormalizeResult,
    type IBrowserQpdfRunResult,
    type TBrowserQpdfEngineRequest,
    type TBrowserQpdfFixedRewriteCommand,
    type TBrowserQpdfReadOnlyCommand,
} from '@contracts/browserQpdfEngine';
import {isBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import {DocumentOpenRefusalError} from '@contracts/documentOpenErrors';
import {isAbortError} from '@contracts/isAbortError';
import type {TPdfAppendAdmission} from '@contracts/pdfAppendAdmission';
import {SerializableError} from '@contracts/serializableError';
import {BrowserLogger} from '@app/utils/browserLogger';
import {
    BrowserQpdfEngineTimeoutError,
    BrowserQpdfEngineUnavailableError,
    isBrowserQpdfEngineUnavailableError,
} from '@app/utils/browserOpenErrors';
import {BrowserPageOpsWorkerUnavailableError, runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {stopPrefetchingBrowserPdfOpenEngines} from '@app/platform/browser-api/warmBrowserPdfOpenEngines';

export {BrowserQpdfEngineTimeoutError, BrowserQpdfEngineUnavailableError, isBrowserQpdfEngineUnavailableError};
import {BrowserWorkerClient, BrowserWorkerRequestOwner, canUseBrowserWorker} from '@app/platform/browser-api/browserWorkerClient';
import {settleBrowserWorkerResult, type ITypedPendingBrowserWorkerRequest} from '@app/platform/browser-api/settleBrowserWorkerResult';
import {opfsFileHandle} from '@app/platform/browser/opfsFileHandle';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {getErrorMessage} from '@app/utils/error';
import * as v from 'valibot';
import {QPDF_LOSSLESS_REWRITE_TIMEOUT_MS} from '@pdf-core/qpdfCommands';

// Each command instantiates and drops its Emscripten FS/WASM memory when done,
// keeping only the compiled module; a 15 s idle TTL avoids cold-booting the
// worker and re-importing the module on sequential qpdf commands.
const ENGINE_IDLE_TTL_MS = 15_000;
// Desktop bounds a whole-file qpdf rewrite by ten minutes.
const DEFAULT_TIMEOUT_MS = QPDF_LOSSLESS_REWRITE_TIMEOUT_MS;

type TRequestType = TBrowserQpdfEngineRequest['type'];
type TPendingEngineRequest = ITypedPendingBrowserWorkerRequest<TRequestType, unknown>;

export interface IBrowserQpdfRequestOptions {
    signal?: AbortSignal;
    /** Ends the engine when the command takes longer; defaults to desktop's rewrite bound. */
    timeoutMs?: number;
}

export interface IBrowserQpdfFileOutputOptions extends IBrowserQpdfRequestOptions {
    /**
     * The store path (`opfsFileHandle`) of a file this call owns exclusively, in a directory that exists. The
     * engine writes the rewrite there by position instead of returning bytes, so neither input nor output is
     * bounded by one contiguous buffer, and leaves it empty when qpdf fails, a stream exceeds wasm32 limits
     * (`too-large`) or the store is full (`QuotaExceededError`). Canceling or a timeout ends the engine, which
     * releases the file's handle; the file is then the caller's scratch to discard.
     */
    outputFile: string;
}

/** A rewrite into a store file: `output` is that file once qpdf exited 0 or 3, read from the store, not copied. */
export interface IBrowserQpdfFileOutputResult extends Omit<IBrowserQpdfRunResult, 'output'> {
    output: File | null;
}

function createEngineClient() {
    return new BrowserWorkerClient<TPendingEngineRequest>({
        idleTtlMs: ENGINE_IDLE_TTL_MS,
        preloadWasmPaths: () => [`/wasm/evb-qpdf.wasm?revision=${BROWSER_QPDF_ENGINE_REVISION}`],
        createWorker: () => {
            // The worker downloads the engine itself, so a download started ahead of an open gives it the network.
            stopPrefetchingBrowserPdfOpenEngines();
            return new Worker(new URL('./browserQpdfEngine.worker.ts', import.meta.url), {type: 'module'});
        },
        createError: (event) =>
            new BrowserQpdfEngineUnavailableError(
                event.error instanceof Error ? event.error.message : event.message || 'The qpdf engine stopped',
            ),
        handleMessage: settleBrowserWorkerResult,
    });
}

let owner: BrowserWorkerRequestOwner<TPendingEngineRequest> | null = null;

/** One engine at a time: each holds whole documents in memory. */
function getOwner() {
    owner ??= new BrowserWorkerRequestOwner(createEngineClient, 1);
    return owner;
}

const INPUT_KEYS = ['input', 'primaryInput', 'secondaryInput'] as const;

function requestEngine<TSchema extends v.GenericSchema>(
    type: TRequestType,
    payload: Record<string, unknown>,
    schema: TSchema,
    options: IBrowserQpdfRequestOptions,
): Promise<v.InferOutput<TSchema>> {
    type TResult = v.InferOutput<TSchema>;
    const {signal} = options;
    signal?.throwIfAborted();
    if (!canUseBrowserWorker()) {
        return Promise.reject(new BrowserQpdfEngineUnavailableError('This browser cannot run the qpdf engine worker'));
    }
    // Bytes are transferred to the engine; a Blob is posted by reference and read there by range.
    const message = {...payload};
    const transfer: ArrayBuffer[] = [];
    for (const key of INPUT_KEYS) {
        const value = message[key];
        if (value instanceof Uint8Array) {
            const bytes = toTransferableUint8Array(value);
            message[key] = bytes;
            if (!transfer.includes(bytes.buffer)) {
                transfer.push(bytes.buffer);
            }
        }
    }
    const engines = getOwner();
    const requestId = engines.createRequestId();
    const createAbortError = () => (signal?.reason instanceof Error ? signal.reason : new DOMException('qpdf was canceled', 'AbortError'));
    const onAbort = () => engines.cancel(requestId, createAbortError());
    signal?.addEventListener('abort', onAbort, {once: true});
    return engines
        .run(
            requestId,
            (client, isAdmitted) =>
                new Promise<TResult>((resolve, reject) => {
                    if (!isAdmitted()) {
                        reject(createAbortError());
                        return;
                    }
                    const worker = client.getWorker();
                    client.registerPendingRequest(
                        requestId,
                        {
                            requestType: type,
                            reject,
                            resolveData: (data) => {
                                const parsed = v.safeParse(schema, data, {abortEarly: true});
                                if (!parsed.success) {
                                    return false;
                                }
                                resolve(parsed.output);
                                return true;
                            },
                        },
                        () => new BrowserQpdfEngineTimeoutError(options.timeoutMs ?? DEFAULT_TIMEOUT_MS),
                        options.timeoutMs ?? DEFAULT_TIMEOUT_MS,
                    );
                    worker.postMessage(
                        {
                            id: requestId,
                            type,
                            payload: message,
                        },
                        transfer,
                    );
                }),
        )
        .finally(() => signal?.removeEventListener('abort', onAbort));
}

/** The written store file behind a receipt, checked against the length the engine wrote. */
async function readFileOutput(path: string, receipt: IBrowserQpdfFileRunResult): Promise<IBrowserQpdfFileOutputResult> {
    const {outputLength, ...diagnostics} = receipt;
    if (outputLength === null) {
        return {
            ...diagnostics,
            output: null,
        };
    }
    const output = await (await opfsFileHandle(path)).getFile();
    if (output.size !== outputLength) {
        throw new SerializableError({
            code: BROWSER_QPDF_ENGINE_ERROR_CODES.failed,
            message: `The qpdf output file holds ${output.size} bytes, not the ${outputLength} the engine wrote`,
        });
    }
    return {
        ...diagnostics,
        output,
    };
}

/** Runs a named command, returning its output as bytes or, given `outputFile`, as that store file. */
function runEngineCommand(
    payload: Record<string, unknown>,
    options: IBrowserQpdfRequestOptions | IBrowserQpdfFileOutputOptions,
): Promise<IBrowserQpdfRunResult | IBrowserQpdfFileOutputResult> {
    if (!('outputFile' in options)) {
        return requestEngine('run', payload, BROWSER_QPDF_RUN_RESULT_SCHEMA, options);
    }
    const {outputFile} = options;
    return requestEngine('run', {...payload, outputFile}, BROWSER_QPDF_FILE_RUN_RESULT_SCHEMA, options).then(
        (receipt) => readFileOutput(outputFile, receipt),
        (error: unknown) => {
            // The store's own refusal, so callers read it as every other full-store write.
            if (error instanceof SerializableError && error.code === BROWSER_QPDF_ENGINE_ERROR_CODES.storageFull) {
                throw new DOMException(error.message, 'QuotaExceededError');
            }
            throw error;
        },
    );
}

/**
 * Runs one of desktop's qpdf commands (`@pdf-core/qpdfCommands`) on a PDF.
 * The engine takes bytes over; a Blob, such as a store document's
 * `readableBlob`, stays the caller's and is read by range. The caller applies desktop's exit policy:
 * `isQpdfSuccessExitCode`, with warnings from `extractQpdfWarnings`.
 * Canceling or a timeout ends the engine mid-command. A rewrite given `outputFile` writes there.
 */
export function runBrowserQpdfCommand(
    command: TBrowserQpdfFixedRewriteCommand,
    input: Uint8Array | Blob,
    options: IBrowserQpdfFileOutputOptions,
): Promise<IBrowserQpdfFileOutputResult>;
export function runBrowserQpdfCommand(
    command: TBrowserQpdfReadOnlyCommand | TBrowserQpdfFixedRewriteCommand,
    input: Uint8Array | Blob,
    options?: IBrowserQpdfRequestOptions,
): Promise<IBrowserQpdfRunResult>;
export function runBrowserQpdfCommand(
    command: TBrowserQpdfReadOnlyCommand | TBrowserQpdfFixedRewriteCommand,
    input: Uint8Array | Blob,
    options: IBrowserQpdfRequestOptions | IBrowserQpdfFileOutputOptions = {},
) {
    return runEngineCommand(
        {
            command,
            input,
        },
        options,
    );
}

/**
 * Optimize PDF's closing qpdf pass (`getQpdfOptimizeRewriteArgs`): the
 * request names its two flags, and the engine builds the command line.
 */
export function runBrowserQpdfOptimizeRewrite(
    input: Uint8Array | Blob,
    optimize: {compressStreams: boolean; linearize: boolean},
    options: IBrowserQpdfFileOutputOptions,
): Promise<IBrowserQpdfFileOutputResult>;
export function runBrowserQpdfOptimizeRewrite(
    input: Uint8Array | Blob,
    optimize: {compressStreams: boolean; linearize: boolean},
    options?: IBrowserQpdfRequestOptions,
): Promise<IBrowserQpdfRunResult>;
export function runBrowserQpdfOptimizeRewrite(
    input: Uint8Array | Blob,
    optimize: {compressStreams: boolean; linearize: boolean},
    options: IBrowserQpdfRequestOptions | IBrowserQpdfFileOutputOptions = {},
) {
    return runEngineCommand(
        {
            command: BROWSER_QPDF_OPTIMIZE_COMMAND,
            input,
            optimize: {
                compressStreams: optimize.compressStreams,
                linearize: optimize.linearize,
            },
        },
        options,
    );
}

/**
 * Scan Cleanup's compact assembly, desktop's `qpdf <primary> --coalesce-contents --pages ... -- <output>`
 * (`assembleWithCompactSourcePages`): `runs` name the output's pages in order, each a 1-based inclusive range
 * of the preserved split (`primary`, which also gives the output its catalog and provenance stamp) or of the
 * rasterized PDF (`secondary`). Coalescing leaves each page one content stream and keeps image data as is.
 */
export function runBrowserQpdfCompactInterleave(
    primaryInput: Uint8Array | Blob,
    secondaryInput: Uint8Array | Blob,
    runs: readonly IBrowserQpdfInterleaveRun[],
    options: IBrowserQpdfFileOutputOptions,
): Promise<IBrowserQpdfFileOutputResult>;
export function runBrowserQpdfCompactInterleave(
    primaryInput: Uint8Array | Blob,
    secondaryInput: Uint8Array | Blob,
    runs: readonly IBrowserQpdfInterleaveRun[],
    options?: IBrowserQpdfRequestOptions,
): Promise<IBrowserQpdfRunResult>;
export function runBrowserQpdfCompactInterleave(
    primaryInput: Uint8Array | Blob,
    secondaryInput: Uint8Array | Blob,
    runs: readonly IBrowserQpdfInterleaveRun[],
    options: IBrowserQpdfRequestOptions | IBrowserQpdfFileOutputOptions = {},
) {
    return runEngineCommand(
        {
            command: BROWSER_QPDF_COMPACT_INTERLEAVE_COMMAND,
            primaryInput,
            secondaryInput,
            runs: runs.map(({source, firstPage, lastPage}) => ({
                source,
                firstPage,
                lastPage,
            })),
        },
        options,
    );
}

async function readAppendAdmission(input: Uint8Array | Blob, options: IBrowserQpdfRequestOptions): Promise<TPdfAppendAdmission> {
    const source = input instanceof Blob ? input : new Blob([input as Uint8Array<ArrayBuffer>]);
    if (source.size === 0 || source.size > BROWSER_QPDF_MAX_INPUT_BYTES) {
        throw new SerializableError({
            code: BROWSER_QPDF_ENGINE_ERROR_CODES.failed,
            message: 'Invalid browser qpdf engine request',
        });
    }
    let result;
    try {
        result = await runBrowserPageOpsWorkerRequest(
            'appendAdmission',
            {source},
            {
                requireWorker: true,
                ...(options.signal ? {signal: options.signal} : {}),
                ...(options.timeoutMs === undefined ? {} : {timeoutMs: options.timeoutMs}),
            },
        );
    } catch (error) {
        if (options.signal?.aborted) {
            throw error;
        }
        if (error instanceof BrowserPageOpsWorkerUnavailableError) {
            throw new BrowserQpdfEngineUnavailableError(error.message);
        }
        throw new BrowserQpdfEngineUnavailableError(getErrorMessage(error));
    }
    if (isBrowserPageOpsWasmFailure(result)) {
        if (result.error.code === 'io' || result.error.code === 'timeout') {
            throw new BrowserQpdfEngineUnavailableError(result.error.message);
        }
        throw new SerializableError({
            code: BROWSER_QPDF_ENGINE_ERROR_CODES.failed,
            message: result.error.message,
        });
    }
    return result;
}

async function repairBrowserPdfPageTree(source: Blob, options: IBrowserQpdfRequestOptions): Promise<Blob> {
    let result;
    try {
        result = await runBrowserPageOpsWorkerRequest(
            'repairPageTree',
            {source},
            {
                requireWorker: true,
                ...(options.signal ? {signal: options.signal} : {}),
                ...(options.timeoutMs === undefined ? {} : {timeoutMs: options.timeoutMs}),
            },
        );
    } catch (error) {
        if (options.signal?.aborted) {
            throw error;
        }
        if (error instanceof BrowserPageOpsWorkerUnavailableError) {
            throw new BrowserQpdfEngineUnavailableError(error.message);
        }
        throw new SerializableError({
            code: BROWSER_QPDF_ENGINE_ERROR_CODES.rewriteFailed,
            message: getErrorMessage(error),
        });
    }
    if (isBrowserPageOpsWasmFailure(result)) {
        if (result.error.code === 'no-pages') {
            throw new DocumentOpenRefusalError('no-pages', result.error.message);
        }
        if (result.error.code === 'io' || result.error.code === 'timeout') {
            throw new BrowserQpdfEngineUnavailableError(result.error.message);
        }
        throw new SerializableError({
            code: BROWSER_QPDF_ENGINE_ERROR_CODES.rewriteFailed,
            message: result.error.message,
        });
    }
    return result.data.byteLength > 0 ? new Blob([source, result.data as Uint8Array<ArrayBuffer>], {type: 'application/pdf'}) : source;
}

/**
 * Translates open-time append-base normalization errors into either a no-write
 * fallback (when browser engines are unavailable) or a typed open refusal.
 */
export function handleNormalizeBrowserAppendBaseError(error: unknown, fileName: string): null {
    if (isBrowserQpdfEngineUnavailableError(error)) {
        BrowserLogger.warn('working-copy', 'The qpdf engine is unavailable; the PDF opens without append admission', {
            error: getErrorMessage(error),
        });
        return null;
    }
    if (error instanceof DocumentOpenRefusalError) {
        throw new DocumentOpenRefusalError(error.code, error.message, {
            cause: error,
            fileName,
        });
    }
    if (error instanceof SerializableError && error.code === BROWSER_QPDF_ENGINE_ERROR_CODES.rewriteFailed) {
        throw new DocumentOpenRefusalError('invalid-pdf', `PDF rewrite failed: ${getErrorMessage(error)}`, {
            cause: error,
            fileName,
        });
    }
    throw error;
}

/**
 * Desktop's open-time append admission and repair: judges the PDF in the shared
 * page-ops worker, spawns qpdf only for `xref` damage, and runs native
 * page-tree repair in the page-ops worker for `page-tree` damage.
 */
export async function normalizeBrowserPdfAppendBase(
    input: Uint8Array | Blob,
    options: IBrowserQpdfRequestOptions = {},
): Promise<IBrowserQpdfNormalizeResult> {
    options.signal?.throwIfAborted();
    if (!canUseBrowserWorker()) {
        throw new BrowserQpdfEngineUnavailableError('This browser cannot run the qpdf engine worker');
    }
    const initialSource = input instanceof Blob ? input : new Blob([input as Uint8Array<ArrayBuffer>], {type: 'application/pdf'});
    const initialAdmission = await readAppendAdmission(initialSource, options);
    if (initialAdmission.verdict !== 'repairable') {
        return {
            verdict: initialAdmission.verdict,
            output: null,
            stderr: '',
        };
    }

    let currentBlob = initialSource;
    let currentAdmission: TPdfAppendAdmission = initialAdmission;
    let stderr = '';
    let ranNativeRepair = false;

    if (currentAdmission.verdict === 'repairable' && currentAdmission.repairKind === 'xref') {
        const rewrite = await runBrowserQpdfCommand('rewrite', currentBlob, options);
        if (rewrite.output === null) {
            throw new SerializableError({
                code: BROWSER_QPDF_ENGINE_ERROR_CODES.rewriteFailed,
                message: `qpdf exited with code ${rewrite.exitCode}: ${rewrite.stderr.trim()}`,
            });
        }
        stderr = rewrite.stderr;
        currentBlob = new Blob([rewrite.output as Uint8Array<ArrayBuffer>], {type: 'application/pdf'});
        currentAdmission = await readAppendAdmission(currentBlob, options);
        if (currentAdmission.verdict === 'repairable' && currentAdmission.repairKind === 'xref') {
            throw new SerializableError({
                code: BROWSER_QPDF_ENGINE_ERROR_CODES.rewriteFailed,
                message: 'The rewritten PDF still cannot take an edit',
            });
        }
    }

    if (currentAdmission.verdict === 'repairable' && currentAdmission.repairKind === 'page-tree') {
        currentBlob = await repairBrowserPdfPageTree(currentBlob, options);
        ranNativeRepair = true;
        currentAdmission = await readAppendAdmission(currentBlob, options);
    }

    if (currentAdmission.verdict === 'repairable') {
        throw new SerializableError({
            code: BROWSER_QPDF_ENGINE_ERROR_CODES.rewriteFailed,
            message: 'The rewritten PDF still cannot take an edit',
        });
    }
    if (ranNativeRepair && currentAdmission.verdict === 'limited') {
        throw new SerializableError({
            code: BROWSER_QPDF_ENGINE_ERROR_CODES.rewriteFailed,
            message: currentAdmission.reason,
        });
    }
    return {
        verdict: 'repairable',
        output: currentBlob,
        stderr,
    };
}

function isNonRecoverableConformanceError(error: unknown) {
    if (error instanceof BrowserPageOpsWorkerUnavailableError || isBrowserQpdfEngineUnavailableError(error)) {
        return true;
    }
    const code = error instanceof SerializableError ? error.code : undefined;
    return code === 'too-large' || code === 'native-unavailable' || code === 'io' || code === 'timeout';
}

async function readBrowserPdfStructuralSignature(source: Blob, options: IBrowserQpdfRequestOptions) {
    const facts = await runBrowserPageOpsWorkerRequest(
        'conformance',
        {source},
        {
            dedicated: true,
            requireWorker: true,
            ...(options.signal ? {signal: options.signal} : {}),
            ...(options.timeoutMs === undefined ? {} : {timeoutMs: options.timeoutMs}),
        },
    );
    return facts.isSigned;
}

/**
 * Structural pre-rewrite signature probe matching desktop's
 * `analyzePdfConformancePath(..., {markerEvidence: 'structural-only'})`:
 * reads structural `isSigned`, retries once on `conformance-repair` output when
 * xref damage prevents direct indexing, and fails closed (`true`) when the probe
 * is inconclusive so a signed original is never overwritten in place.
 */
export async function probeBrowserPdfSignedOrInconclusive(
    input: Uint8Array | Blob,
    options: IBrowserQpdfRequestOptions = {},
): Promise<boolean> {
    options.signal?.throwIfAborted();
    const source = input instanceof Blob ? input : new Blob([input as Uint8Array<ArrayBuffer>]);
    if (source.size === 0) {
        return true;
    }
    try {
        return await readBrowserPdfStructuralSignature(source, options);
    } catch (error) {
        if (options.signal?.aborted || isAbortError(error)) {
            throw error;
        }
        if (isNonRecoverableConformanceError(error) || source.size > BROWSER_QPDF_MAX_INPUT_BYTES) {
            return true;
        }
    }
    try {
        const repaired = await runBrowserQpdfCommand('conformance-repair', source, options);
        if (repaired.output === null || repaired.output.byteLength === 0) {
            return true;
        }
        return await readBrowserPdfStructuralSignature(new Blob([repaired.output as Uint8Array<ArrayBuffer>]), options);
    } catch (error) {
        if (options.signal?.aborted || isAbortError(error)) {
            throw error;
        }
        return true;
    }
}
