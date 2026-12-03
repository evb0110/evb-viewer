import {readFileSync, statSync} from 'node:fs';
import {dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    U32_BYTES,
} from '@contracts/browserPageOpsWasm.generated';
import {hasNativeErrorCode} from '@contracts/nativeErrors';
import {createPdfPageOpsWasmRunner, PdfPageOpsNativeError, resolvePdfPageOpsWasmPath} from '@node-runtime/pdfPageOpsWasmRunner';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {createPdfDerivedView, PdfDerivedViewError, type IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import {chainJobBrokerRunContext, type IJobBrokerRunContext, type JobBroker} from '@electron/resources/jobBroker';
import {runtimeConfig} from '@electron/runtimeConfig';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {isSameFileIdentity, readFileIdentity, type IFileIdentity} from '@electron/utils/fileIdentity';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {
    detectSourceDpiDetails as detectCoreSourceDpiDetails,
    type IDetectSourceDpiOptions,
    type TSourceDpiLog,
} from '@evb/scan-cleanup/core/sourceDpiDetection';
import {type ISourceDpiDetectionResult, type TPdfEncryptedAccessOutcome, type TScanCleanupRunCommand} from '@evb/scan-cleanup/core/types';
export {detectSourceDpiFromPageSizes} from '@evb/scan-cleanup/core/types';
export type {IDetectSourceDpiOptions, TPdfEncryptedAccessOutcome, TSourceDpiLog};

const __dirname = dirname(fileURLToPath(import.meta.url));
const isPackaged = __dirname.includes('app.asar');
const textEncoder = new TextEncoder();
const requestMagicBytes = textEncoder.encode(REQUEST_MAGIC);
const CAPABILITY_CACHE_MAX_ENTRIES = 16;
const capabilityCache = new Map<string, boolean>();

function encodeZeroSourceCapabilityProbe(operation: number, afterPage = 0, tail?: Uint8Array): Uint8Array {
    const tailBytes = tail ?? new Uint8Array(0);
    const buffer = new Uint8Array(FILE_REQUEST_HEADER.bytes + tailBytes.byteLength);
    const view = new DataView(buffer.buffer);
    buffer.set(requestMagicBytes, FILE_REQUEST_HEADER.magic);
    view.setUint32(FILE_REQUEST_HEADER.version, REQUEST_VERSION_FILES, true);
    view.setUint32(FILE_REQUEST_HEADER.operation, operation, true);
    view.setUint32(FILE_REQUEST_HEADER.sourceCount, 0, true);
    view.setUint32(FILE_REQUEST_HEADER.afterPage, afterPage, true);
    view.setUint32(FILE_REQUEST_HEADER.pageCount, 0, true);
    if (tailBytes.byteLength > 0) {
        buffer.set(tailBytes, FILE_REQUEST_HEADER.bytes);
    }
    return buffer;
}

function resolveDefaultElectronPageOpsWasmPath(): string | null {
    return resolvePdfPageOpsWasmPath({
        currentDir: __dirname,
        ...(runtimeConfig.pdfPageOpsPath === undefined ? {} : {envOverridePath: runtimeConfig.pdfPageOpsPath}),
        isPackaged,
    });
}

/**
 * Verifies that `evb-pdf-page-ops.wasm` loads, passes ABI validation, and
 * dispatches all three scan-cleanup raster operations: I1
 * (`inspectScanCleanupPdfFile`, Op 45), I2 (`extractMrcLayerFile`, Op 46),
 * and I3 (`extractMrcDecodedFile`, Op 48). Results are cached by file identity
 * so repeated UI/preview checks are O(1).
 */
export function verifyPdfPageOpsRasterCapabilities(wasmPath?: string | null): boolean {
    const resolvedPath = wasmPath === undefined ? resolveDefaultElectronPageOpsWasmPath() : wasmPath;
    if (!resolvedPath) {
        return false;
    }
    let cacheKey: string;
    try {
        const st = statSync(resolvedPath, {bigint: true});
        if (!st.isFile() || st.size <= 0n) {
            return false;
        }
        cacheKey = `${resolvedPath}:${st.dev.toString()}:${st.ino.toString()}:${st.size.toString()}:${st.mtimeNs.toString()}`;
    } catch {
        return false;
    }
    const cached = capabilityCache.get(cacheKey);
    if (cached !== undefined) {
        return cached;
    }

    let verified = false;
    try {
        const wasmModule = new WebAssembly.Module(readFileSync(resolvedPath));
        const runner = createPdfPageOpsWasmRunner(wasmModule);
        const emptyIo = {
            sources: [],
            extraOpenOrder: [],
            sink: null,
            memory: null,
        };
        try {
            // I1 (Op 45): zero-source session close returns a valid response.
            const i1Output = runner.runFileRequest(
                encodeZeroSourceCapabilityProbe(OPERATION_CODES.inspectScanCleanupPdfFile, 0x7fff_fffd, textEncoder.encode('close')),
                emptyIo,
            );
            const i1Ok = i1Output.byteLength >= U32_BYTES;

            // I2 (Op 46): zero-source call reaches extract_mrc_layer_file's own argument check.
            let i2Ok = false;
            try {
                runner.runFileRequest(encodeZeroSourceCapabilityProbe(OPERATION_CODES.extractMrcLayerFile), emptyIo);
            } catch (error) {
                i2Ok =
                    error instanceof PdfPageOpsNativeError &&
                    error.code === 'invalid-request' &&
                    error.message.includes('extract-mrc-layer');
            }

            // I3 (Op 48): zero-source call reaches extract_mrc_decoded_file's own argument check.
            let i3Ok = false;
            try {
                runner.runFileRequest(encodeZeroSourceCapabilityProbe(OPERATION_CODES.extractMrcDecodedFile), emptyIo);
            } catch (error) {
                i3Ok =
                    error instanceof PdfPageOpsNativeError &&
                    error.code === 'invalid-request' &&
                    error.message.includes('extract-mrc-decoded');
            }

            verified = i1Ok && i2Ok && i3Ok;
        } finally {
            runner.dispose();
        }
    } catch {
        verified = false;
    }

    if (capabilityCache.size >= CAPABILITY_CACHE_MAX_ENTRIES) {
        capabilityCache.delete(capabilityCache.keys().next().value!);
    }
    capabilityCache.set(cacheKey, verified);
    return verified;
}

export function clearPdfPageOpsRasterCapabilityCacheForTests() {
    capabilityCache.clear();
}

export interface IElectronDetectSourceDpiOptions extends IDetectSourceDpiOptions {
    /** Optional job-scoped D23 empty-password decrypt view shared across batches. */
    decryptScope?: IPdfJobDecryptScope | undefined;
    /** Optional source file witness pinned by the caller for single-call D23 decrypt checks. */
    sourceWitness?: IFileIdentity | undefined;
    /** Optional scratch directory for a single-call D23 derived view when `decryptScope` is omitted. */
    scratchRoot?: string | undefined;
    /** Optional owner label for a single-call D23 derived view. */
    ownerId?: string | undefined;
    /** Optional test hook overriding `createPdfDerivedView`. */
    createDerivedView?: typeof createPdfDerivedView | undefined;
}

export interface IPdfJobDecryptScopeOptions {
    sourcePath: string;
    sourceWitness?: IFileIdentity | undefined;
    assertRevisionCurrent?: (() => Promise<void>) | undefined;
    scratchRoot?: string | undefined;
    ownerId?: string | undefined;
    brokerRun?: IJobBrokerRunContext | undefined;
    getBrokerRun?: (() => IJobBrokerRunContext | undefined) | undefined;
    broker?: JobBroker | undefined;
    pageOpsBinaryPath?: string | null | undefined;
    runCommand?: typeof runNativeToolCommand | undefined;
    createDerivedView?: typeof createPdfDerivedView | undefined;
    log?: TSourceDpiLog | undefined;
}

export type TPdfEncryptedDeclinedOutcome = Exclude<TPdfEncryptedAccessOutcome, {kind: 'plain' | 'decrypted'}>;

export interface IPdfJobDecryptScope {
    readonly sourcePath: string;
    readonly outcome: TPdfEncryptedAccessOutcome;
    run<T>(
        operation: (effectivePdfPath: string, trackProof: (proof: Promise<boolean>) => void) => Promise<T>,
        options?: {
            signal?: AbortSignal | undefined;
            brokerRun?: IJobBrokerRunContext | undefined;
        },
    ): Promise<
        {ok: true; value: T; outcome: TPdfEncryptedAccessOutcome} | {ok: false; outcome: TPdfEncryptedDeclinedOutcome; error: unknown}
    >;
    dispose(): Promise<void>;
}

function isSourceWitnessChangedError(error: unknown): boolean {
    if (error instanceof PdfDerivedViewError && error.code === 'SOURCE_REPLACED') {
        return true;
    }
    const message = getErrorMessage(error);
    return /changed on disk while evb-pdf-page-ops was running/iu.test(message);
}

function isCorruptOrTruncatedError(error: unknown): error is {code: 'corrupt-xref' | 'io'} {
    if (hasNativeErrorCode(error) && error.code === 'corrupt-xref') {
        return true;
    }
    if (hasNativeErrorCode(error) && error.code === 'io' && !isSourceWitnessChangedError(error)) {
        return true;
    }
    return false;
}

function classifyDecryptFailure(error: unknown, signal?: AbortSignal): TPdfEncryptedDeclinedOutcome {
    const message = getErrorMessage(error);
    if (signal?.aborted || isAbortError(error) || (error instanceof PdfDerivedViewError && error.code === 'CANCELED')) {
        return {kind: 'canceled', code: 'CANCELED', message};
    }
    if (isSourceWitnessChangedError(error)) {
        return {kind: 'source-replaced', code: 'SOURCE_REPLACED', message};
    }
    if (error instanceof PdfDerivedViewError) {
        if (error.code === 'needs-password') {
            return {kind: 'needs-password', code: 'needs-password', message};
        }
        if (error.code === 'too-large') {
            return {kind: 'too-large', code: 'too-large', message};
        }
        if (error.code === 'unsupported-filter') {
            return {kind: 'unsupported-filter', code: 'unsupported-filter', message};
        }
        if (error.code === 'MEMORY_BUDGET_EXCEEDED' || error.code === 'STAGING_DISK_BUDGET') {
            return {kind: 'budget-exceeded', code: error.code, message};
        }
        return {kind: 'failed', code: error.code, message};
    }
    if (hasNativeErrorCode(error)) {
        if (error.code === 'needs-password') {
            return {kind: 'needs-password', code: 'needs-password', message};
        }
        if (error.code === 'too-large') {
            return {kind: 'too-large', code: 'too-large', message};
        }
        if (error.code === 'unsupported-filter') {
            return {kind: 'unsupported-filter', code: 'unsupported-filter', message};
        }
        if (error.code === 'corrupt-xref' || error.code === 'io') {
            return {kind: 'truncated', code: error.code, message};
        }
        return {kind: 'failed', code: error.code, message};
    }
    if (/truncat|unexpected eof|eof|xref|startxref|trailer/iu.test(message)) {
        return {kind: 'truncated', code: 'corrupt-xref', message};
    }
    return {kind: 'failed', code: 'DECRYPT_FAILED', message};
}

/**
 * Job-scoped D23 access owner: tries the source directly first (reusing any
 * already-decrypted working revision with zero overhead), lazily stages AT MOST
 * ONE `createPdfDerivedView({kind: 'decrypt-empty-password'})` per job on
 * `encrypted`, enforces source witness currency across batches, classifies all
 * encrypted/truncated/budget/cancel/replacement failures into distinct typed
 * outcomes, and disposes the staged view under K1 termination-proof hygiene.
 */
export function createPdfJobDecryptScope(options: IPdfJobDecryptScopeOptions): IPdfJobDecryptScope {
    const createDerivedView = options.createDerivedView ?? createPdfDerivedView;
    let initialWitness: IFileIdentity | null | undefined = options.sourceWitness;
    let derivedView: IPdfDerivedView | null = null;
    let currentOutcome: TPdfEncryptedAccessOutcome = {kind: 'plain'};
    let declined: {outcome: TPdfEncryptedDeclinedOutcome; error: unknown} | null = null;
    let decryptAttempt: Promise<
        {ok: true; view: IPdfDerivedView} | {ok: false; outcome: TPdfEncryptedDeclinedOutcome; error: unknown}
    > | null = null;
    let disposed = false;

    const ensureInitialWitness = async (): Promise<IFileIdentity | null> => {
        if (initialWitness === undefined) {
            initialWitness = await readFileIdentity(options.sourcePath);
        }
        return initialWitness;
    };

    const assertSourceUnchanged = async () => {
        await options.assertRevisionCurrent?.();
        if (initialWitness !== undefined && initialWitness !== null) {
            const currentIdentity = await readFileIdentity(options.sourcePath);
            if (!isSameFileIdentity(currentIdentity, initialWitness)) {
                const err = new PdfDerivedViewError('SOURCE_REPLACED', 'Original PDF source was modified or replaced during batch');
                currentOutcome = {kind: 'source-replaced', code: 'SOURCE_REPLACED', message: err.message};
                throw err;
            }
        }
    };

    const ensureDecryptedView = async (
        signal: AbortSignal | undefined,
        callBrokerRun: IJobBrokerRunContext | undefined,
    ): Promise<{ok: true; view: IPdfDerivedView} | {ok: false; outcome: TPdfEncryptedDeclinedOutcome; error: unknown}> => {
        if (derivedView !== null) {
            return {ok: true, view: derivedView};
        }
        if (declined !== null) {
            return {ok: false, ...declined};
        }
        if (decryptAttempt !== null) {
            return decryptAttempt;
        }
        const effectiveBrokerRun = callBrokerRun ?? options.getBrokerRun?.() ?? options.brokerRun;
        const attempt = (async () => {
            try {
                const witness = await ensureInitialWitness();
                const view = await createDerivedView({
                    kind: 'decrypt-empty-password',
                    sourcePath: options.sourcePath,
                    ...(witness === null ? {} : {sourceWitness: witness}),
                    ...(options.assertRevisionCurrent === undefined ? {} : {assertRevisionCurrent: options.assertRevisionCurrent}),
                    ...(options.scratchRoot === undefined ? {} : {scratchRoot: options.scratchRoot}),
                    ...(options.ownerId === undefined ? {} : {ownerId: options.ownerId}),
                    ...(effectiveBrokerRun === undefined ? {} : {brokerRun: effectiveBrokerRun}),
                    ...(options.broker === undefined ? {} : {broker: options.broker}),
                    ...(options.pageOpsBinaryPath === undefined ? {} : {pageOpsBinaryPath: options.pageOpsBinaryPath}),
                    ...(options.runCommand === undefined ? {} : {runCommand: options.runCommand}),
                    ...(signal === undefined ? {} : {signal}),
                });
                if (disposed) {
                    await view.dispose().catch(() => undefined);
                    throw new PdfDerivedViewError('DISPOSED', 'Encrypted PDF access scope was disposed while staging derived view');
                }
                derivedView = view;
                currentOutcome = {
                    kind: 'decrypted',
                    encryptionRevision: view.encryptionRevision ?? null,
                };
                return {ok: true as const, view};
            } catch (decryptError) {
                if (getUnprovenNativeTerminationDetail(decryptError) !== undefined) {
                    throw decryptError;
                }
                const classified = classifyDecryptFailure(decryptError, signal);
                currentOutcome = classified;
                if (classified.kind === 'canceled') {
                    throw isAbortError(decryptError) ? decryptError : abortErrorFromSignal(signal!);
                }
                if (classified.kind === 'source-replaced') {
                    throw decryptError instanceof PdfDerivedViewError
                        ? decryptError
                        : new PdfDerivedViewError('SOURCE_REPLACED', classified.message, {cause: decryptError});
                }
                declined = {outcome: classified, error: decryptError};
                options.log?.(
                    'debug',
                    `D23 empty-password decrypt declined (${classified.kind}: ${classified.message}); inventory remains incomplete`,
                );
                return {ok: false as const, outcome: classified, error: decryptError};
            }
        })();
        decryptAttempt = attempt;
        try {
            return await attempt;
        } catch (error) {
            if (decryptAttempt === attempt) {
                decryptAttempt = null;
            }
            throw error;
        }
    };

    const assertDerivedViewCurrent = async (view: IPdfDerivedView) => {
        try {
            await view.assertCurrent();
        } catch (currencyError) {
            if (isSourceWitnessChangedError(currencyError)) {
                currentOutcome = {
                    kind: 'source-replaced',
                    code: 'SOURCE_REPLACED',
                    message: getErrorMessage(currencyError),
                };
            }
            throw currencyError;
        }
    };

    const runOnDerivedView = async <T>(
        view: IPdfDerivedView,
        operation: (effectivePdfPath: string, trackProof: (proof: Promise<boolean>) => void) => Promise<T>,
        signal: AbortSignal | undefined,
    ): Promise<
        {ok: true; value: T; outcome: TPdfEncryptedAccessOutcome} | {ok: false; outcome: TPdfEncryptedDeclinedOutcome; error: unknown}
    > => {
        await assertDerivedViewCurrent(view);
        try {
            const value = await operation(view.path, (proof) => {
                try {
                    view.trackConsumerTerminationProof(proof);
                } catch {
                    // Ignore late registration if scope is already disposing.
                }
            });
            await assertDerivedViewCurrent(view);
            return {ok: true, value, outcome: currentOutcome};
        } catch (error) {
            if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                throw error;
            }
            if (signal?.aborted || isAbortError(error)) {
                currentOutcome = {kind: 'canceled', code: 'CANCELED', message: getErrorMessage(error)};
                throw error;
            }
            if (isSourceWitnessChangedError(error)) {
                const replaced = new PdfDerivedViewError('SOURCE_REPLACED', getErrorMessage(error), {cause: error});
                currentOutcome = {kind: 'source-replaced', code: 'SOURCE_REPLACED', message: replaced.message};
                throw replaced;
            }
            if (isCorruptOrTruncatedError(error)) {
                const outcome: TPdfEncryptedDeclinedOutcome = {
                    kind: 'truncated',
                    code: error.code,
                    message: getErrorMessage(error),
                };
                currentOutcome = outcome;
                declined = {outcome, error};
                return {ok: false, outcome, error};
            }
            throw error;
        }
    };

    return {
        sourcePath: options.sourcePath,
        get outcome() {
            return currentOutcome;
        },
        async run(operation, runOptions) {
            if (disposed) {
                throw new PdfDerivedViewError('DISPOSED', 'Encrypted PDF access scope has already been disposed');
            }
            const signal = runOptions?.signal;
            if (signal?.aborted) {
                const abortErr = abortErrorFromSignal(signal);
                currentOutcome = {kind: 'canceled', code: 'CANCELED', message: abortErr.message};
                throw abortErr;
            }
            if (derivedView !== null) {
                return runOnDerivedView(derivedView, operation, signal);
            }
            if (declined !== null) {
                await assertSourceUnchanged();
                return {ok: false, ...declined};
            }

            await ensureInitialWitness();
            await assertSourceUnchanged();
            try {
                const value = await operation(options.sourcePath, () => undefined);
                await assertSourceUnchanged();
                currentOutcome = {kind: 'plain'};
                return {ok: true, value, outcome: currentOutcome};
            } catch (error) {
                if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                    throw error;
                }
                if (signal?.aborted || isAbortError(error)) {
                    currentOutcome = {kind: 'canceled', code: 'CANCELED', message: getErrorMessage(error)};
                    throw error;
                }
                if (isSourceWitnessChangedError(error)) {
                    const replaced = new PdfDerivedViewError('SOURCE_REPLACED', getErrorMessage(error), {cause: error});
                    currentOutcome = {kind: 'source-replaced', code: 'SOURCE_REPLACED', message: replaced.message};
                    throw replaced;
                }
                if (isCorruptOrTruncatedError(error)) {
                    const outcome: TPdfEncryptedDeclinedOutcome = {
                        kind: 'truncated',
                        code: error.code,
                        message: getErrorMessage(error),
                    };
                    currentOutcome = outcome;
                    declined = {outcome, error};
                    return {ok: false, outcome, error};
                }
                if (hasNativeErrorCode(error) && error.code === 'encrypted') {
                    const decrypted = await ensureDecryptedView(signal, runOptions?.brokerRun);
                    if (!decrypted.ok) {
                        return {ok: false, outcome: decrypted.outcome, error: decrypted.error};
                    }
                    return runOnDerivedView(decrypted.view, operation, signal);
                }
                throw error;
            }
        },
        async dispose() {
            disposed = true;
            const pending = decryptAttempt;
            decryptAttempt = null;
            if (pending !== null) {
                await pending.catch(() => undefined);
            }
            const viewToDispose = derivedView;
            derivedView = null;
            if (viewToDispose !== null) {
                await viewToDispose.dispose();
            }
        },
    };
}

function resolveElectronPageOpsWasmPath(options?: IDetectSourceDpiOptions): IDetectSourceDpiOptions | undefined {
    if (options?.pdfPageOpsBinary !== undefined) {
        return {pdfPageOpsBinary: options.pdfPageOpsBinary};
    }
    const wasmPath = resolveDefaultElectronPageOpsWasmPath();
    return wasmPath === null ? undefined : {pdfPageOpsBinary: wasmPath};
}

function createBrokerBoundRunCommand(
    brokerRun: IJobBrokerRunContext | undefined,
    runCommand?: TScanCleanupRunCommand,
    extraProofSink?: (proof: Promise<boolean>) => void,
): TScanCleanupRunCommand {
    if (runCommand !== undefined) {
        if (extraProofSink === undefined) {
            return runCommand;
        }
        return (command, args, options) => {
            const {onTerminationProof: innerProof, ...restOptions} = options ?? {};
            return runCommand(command, args, {
                ...restOptions,
                onTerminationProof: (proof) => {
                    extraProofSink(proof);
                    innerProof?.(proof);
                },
            });
        };
    }
    if (brokerRun === undefined) {
        if (extraProofSink === undefined) {
            return runNativeToolCommand;
        }
        return (command, args, options) => {
            const {onTerminationProof: innerProof, ...restOptions} = options ?? {};
            return runNativeToolCommand(command, args, {
                ...restOptions,
                onTerminationProof: (proof) => {
                    extraProofSink(proof);
                    innerProof?.(proof);
                },
            });
        };
    }
    const maxConcurrency = Math.floor(brokerRun.lease.resources.nativeProcesses);
    if (maxConcurrency < 1) {
        return runNativeToolCommand;
    }
    let active = 0;
    let unprovenFailure: unknown = null;
    const waiters: Array<{
        grant: () => void;
        fail: (error: unknown) => void;
    }> = [];
    const acquireSlot = (signal: AbortSignal | undefined) => {
        if (unprovenFailure !== null) {
            return Promise.reject(unprovenFailure);
        }
        if (active < maxConcurrency) {
            active += 1;
            return Promise.resolve();
        }
        if (signal?.aborted) {
            return Promise.reject(abortErrorFromSignal(signal));
        }
        return new Promise<void>((resolve, reject) => {
            const removeWaiter = () => {
                const index = waiters.indexOf(entry);
                if (index >= 0) {
                    waiters.splice(index, 1);
                }
            };
            const onAbort = () => {
                removeWaiter();
                reject(abortErrorFromSignal(signal!));
            };
            const entry = {
                grant: () => {
                    signal?.removeEventListener('abort', onAbort);
                    active += 1;
                    resolve();
                },
                fail: (error: unknown) => {
                    signal?.removeEventListener('abort', onAbort);
                    reject(error);
                },
            };
            signal?.addEventListener('abort', onAbort, {once: true});
            waiters.push(entry);
        });
    };
    const releaseSlot = () => {
        active = Math.max(0, active - 1);
        if (unprovenFailure !== null) {
            const failure = unprovenFailure;
            while (waiters.length > 0) {
                waiters.shift()!.fail(failure);
            }
            return;
        }
        waiters.shift()?.grant();
    };
    return async (command, args, options) => {
        const {onTerminationProof: innerProof, ...restOptions} = options ?? {};
        await acquireSlot(restOptions.signal);
        let slotUnproven = false;
        try {
            const combinedProof = (proof: Promise<boolean>) => {
                extraProofSink?.(proof);
                innerProof?.(proof);
            };
            return await runNativeToolCommand(command, args, {
                ...restOptions,
                brokerRun: chainJobBrokerRunContext(brokerRun, combinedProof),
            });
        } catch (error) {
            const hasUnprovenTermination =
                getUnprovenNativeTerminationDetail(error) !== undefined ||
                (error instanceof Error && getUnprovenNativeTerminationDetail(error.cause) !== undefined);
            if (hasUnprovenTermination) {
                slotUnproven = true;
                unprovenFailure ??= error;
                while (waiters.length > 0) {
                    waiters.shift()!.fail(unprovenFailure);
                }
            }
            throw error;
        } finally {
            if (!slotUnproven) {
                releaseSlot();
            }
        }
    };
}

function createIncompleteEncryptedResult(outcome: TPdfEncryptedDeclinedOutcome): ISourceDpiDetectionResult {
    return {
        detected: false,
        documentDpi: null,
        compactLayeredPageCount: 0,
        compactLayeredPageCountComplete: false,
        encryptedOutcome: outcome,
        getPageRaster: () => undefined,
    };
}

export async function runWithOwnedDecryptScope<T>(
    scope: IPdfJobDecryptScope | null,
    work: () => Promise<T>,
    unprovenMessage = 'Derived view disposal reported unproven termination',
): Promise<T> {
    let result!: T;
    let primaryError: unknown;
    let hasPrimaryError = false;
    try {
        result = await work();
    } catch (error) {
        primaryError = error;
        hasPrimaryError = true;
    }
    if (scope !== null) {
        try {
            await scope.dispose();
        } catch (disposeError) {
            if (!hasPrimaryError) {
                throw disposeError;
            }
            if (
                getUnprovenNativeTerminationDetail(disposeError) !== undefined &&
                getUnprovenNativeTerminationDetail(primaryError) === undefined
            ) {
                throw new SuppressedError(disposeError, primaryError, unprovenMessage);
            }
        }
    }
    if (hasPrimaryError) {
        throw primaryError;
    }
    return result;
}

export async function detectSourceDpiDetails(
    pdfPath: string,
    log: TSourceDpiLog,
    signal?: AbortSignal,
    pages?: readonly number[],
    onProgress?: (completedPages: number, totalPages: number) => void,
    runCommand?: TScanCleanupRunCommand,
    brokerRun?: IJobBrokerRunContext,
    options?: IElectronDetectSourceDpiOptions,
): Promise<ISourceDpiDetectionResult> {
    const coreOptions = resolveElectronPageOpsWasmPath(options);
    const ownedScope =
        options?.decryptScope === undefined
            ? createPdfJobDecryptScope({
                  sourcePath: pdfPath,
                  ...(options?.sourceWitness === undefined ? {} : {sourceWitness: options.sourceWitness}),
                  ...(options?.scratchRoot === undefined ? {} : {scratchRoot: options.scratchRoot}),
                  ...(options?.ownerId === undefined ? {} : {ownerId: options.ownerId}),
                  ...(brokerRun === undefined ? {} : {brokerRun}),
                  ...(coreOptions?.pdfPageOpsBinary === undefined ? {} : {pageOpsBinaryPath: coreOptions.pdfPageOpsBinary}),
                  ...(options?.createDerivedView === undefined ? {} : {createDerivedView: options.createDerivedView}),
                  log,
              })
            : null;
    const scope = options?.decryptScope ?? ownedScope!;

    return runWithOwnedDecryptScope(ownedScope, async () => {
        const outcome = await scope.run(
            (effectivePdfPath, trackProof) =>
                detectCoreSourceDpiDetails(
                    effectivePdfPath,
                    log,
                    signal,
                    pages,
                    onProgress,
                    createBrokerBoundRunCommand(brokerRun, runCommand, trackProof),
                    coreOptions,
                ),
            {
                ...(signal === undefined ? {} : {signal}),
                ...(brokerRun === undefined ? {} : {brokerRun}),
            },
        );
        if (!outcome.ok) {
            return createIncompleteEncryptedResult(outcome.outcome);
        }
        return Object.assign(outcome.value, {
            encryptedOutcome: outcome.outcome,
        });
    });
}

export async function detectSourceDpi(
    pdfPath: string,
    log: TSourceDpiLog,
    signal?: AbortSignal,
    pages?: readonly number[],
    brokerRun?: IJobBrokerRunContext,
    options?: IElectronDetectSourceDpiOptions,
) {
    return (await detectSourceDpiDetails(pdfPath, log, signal, pages, undefined, undefined, brokerRun, options)).documentDpi;
}
