import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { isRecord } from '@contracts/runtimeGuards';
import { runDesktopEngine } from '@electron/engine';
import { createPdfDerivedView, PdfDerivedViewError, type IPdfDerivedView } from '@electron/pdf/pdfDerivedView';
import type { IJobBrokerRunContext, JobBroker } from '@electron/resources/jobBroker';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';
import { isSameFileIdentity, readFileIdentity, type IFileIdentity } from '@electron/utils/fileIdentity';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import {
    detectSourceDpiDetails as detectCoreSourceDpiDetails,
    type IDetectSourceDpiOptions,
    type TSourceDpiLog,
} from '@evb/scan-cleanup/core/sourceDpiDetection';
import type { ISourceDpiDetectionResult, TPdfEncryptedAccessOutcome, TScanCleanupRunPageOps } from '@evb/scan-cleanup/core/types';
export { detectSourceDpiFromPageSizes } from '@evb/scan-cleanup/core/types';
export type { IDetectSourceDpiOptions, TPdfEncryptedAccessOutcome, TSourceDpiLog };

/**
 * The native Rust document engine always supports Scan Cleanup raster operations.
 */
export async function verifyPdfPageOpsRasterCapabilities(_wasmPath?: string | null): Promise<boolean> {
    return true;
}

export function clearPdfPageOpsRasterCapabilityCacheForTests() {
    // No capability cache needed with the native document engine.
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
    runPageOps?: unknown;
    createDerivedView?: typeof createPdfDerivedView | undefined;
    log?: TSourceDpiLog | undefined;
}

export type TPdfEncryptedDeclinedOutcome = Exclude<TPdfEncryptedAccessOutcome, { kind: 'plain' | 'decrypted' }>;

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
        { ok: true; value: T; outcome: TPdfEncryptedAccessOutcome } | { ok: false; outcome: TPdfEncryptedDeclinedOutcome; error: unknown }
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

function classifyDecryptFailure(error: unknown, signal?: AbortSignal): TPdfEncryptedDeclinedOutcome {
    const message = getErrorMessage(error);
    if (signal?.aborted || isAbortError(error) || (error instanceof PdfDerivedViewError && error.code === 'CANCELED')) {
        return { kind: 'canceled', code: 'CANCELED', message };
    }
    if (isSourceWitnessChangedError(error)) {
        return { kind: 'source-replaced', code: 'SOURCE_REPLACED', message };
    }
    if (error instanceof PdfDerivedViewError) {
        if (error.code === 'needs-password') {
            return { kind: 'needs-password', code: 'needs-password', message };
        }
        if (error.code === 'too-large') {
            return { kind: 'too-large', code: 'too-large', message };
        }
        if (error.code === 'unsupported-filter') {
            return { kind: 'unsupported-filter', code: 'unsupported-filter', message };
        }
        if (error.code === 'MEMORY_BUDGET_EXCEEDED' || error.code === 'STAGING_DISK_BUDGET') {
            return { kind: 'budget-exceeded', code: error.code, message };
        }
        return { kind: 'failed', code: error.code, message };
    }
    if (hasNativeErrorCode(error)) {
        if (error.code === 'needs-password') {
            return { kind: 'needs-password', code: 'needs-password', message };
        }
        if (error.code === 'too-large') {
            return { kind: 'too-large', code: 'too-large', message };
        }
        if (error.code === 'unsupported-filter') {
            return { kind: 'unsupported-filter', code: 'unsupported-filter', message };
        }
        if (error.code === 'corrupt-xref' || error.code === 'io') {
            return { kind: 'truncated', code: error.code, message };
        }
        return { kind: 'failed', code: error.code, message };
    }
    if (/truncat|unexpected eof|eof|xref|startxref|trailer/iu.test(message)) {
        return { kind: 'truncated', code: 'corrupt-xref', message };
    }
    return { kind: 'failed', code: 'DECRYPT_FAILED', message };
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
    let currentOutcome: TPdfEncryptedAccessOutcome = { kind: 'plain' };
    let declined: { outcome: TPdfEncryptedDeclinedOutcome; error: unknown } | null = null;
    let decryptAttempt: Promise<
        { ok: true; view: IPdfDerivedView } | { ok: false; outcome: TPdfEncryptedDeclinedOutcome; error: unknown }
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
                currentOutcome = { kind: 'source-replaced', code: 'SOURCE_REPLACED', message: err.message };
                throw err;
            }
        }
    };

    const ensureDecryptedView = async (
        signal: AbortSignal | undefined,
        callBrokerRun: IJobBrokerRunContext | undefined,
    ): Promise<{ ok: true; view: IPdfDerivedView } | { ok: false; outcome: TPdfEncryptedDeclinedOutcome; error: unknown }> => {
        if (derivedView !== null) {
            return { ok: true, view: derivedView };
        }
        if (declined !== null) {
            return { ok: false, ...declined };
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
                    ...(witness === null ? {} : { sourceWitness: witness }),
                    ...(options.assertRevisionCurrent === undefined ? {} : { assertRevisionCurrent: options.assertRevisionCurrent }),
                    ...(options.scratchRoot === undefined ? {} : { scratchRoot: options.scratchRoot }),
                    ...(options.ownerId === undefined ? {} : { ownerId: options.ownerId }),
                    ...(effectiveBrokerRun === undefined ? {} : { brokerRun: effectiveBrokerRun }),
                    ...(options.broker === undefined ? {} : { broker: options.broker }),
                    ...(options.pageOpsBinaryPath === undefined ? {} : { pageOpsBinaryPath: options.pageOpsBinaryPath }),
                    ...(options.runPageOps === undefined ? {} : { runPageOps: options.runPageOps }),
                    ...(signal === undefined ? {} : { signal }),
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
                return { ok: true as const, view };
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
                        : new PdfDerivedViewError('SOURCE_REPLACED', classified.message, { cause: decryptError });
                }
                declined = { outcome: classified, error: decryptError };
                options.log?.(
                    'debug',
                    `D23 empty-password decrypt declined (${classified.kind}: ${classified.message}); inventory remains incomplete`,
                );
                return { ok: false as const, outcome: classified, error: decryptError };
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

    function handleOperationFailure(error: unknown, signal: AbortSignal | undefined) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        if (signal?.aborted || isAbortError(error)) {
            currentOutcome = { kind: 'canceled', code: 'CANCELED', message: getErrorMessage(error) };
            throw error;
        }
        if (isSourceWitnessChangedError(error)) {
            const replaced = new PdfDerivedViewError('SOURCE_REPLACED', getErrorMessage(error), { cause: error });
            currentOutcome = { kind: 'source-replaced', code: 'SOURCE_REPLACED', message: replaced.message };
            throw replaced;
        }
        if (hasNativeErrorCode(error) && (error.code === 'corrupt-xref' || error.code === 'io')) {
            const outcome: TPdfEncryptedDeclinedOutcome = {
                kind: 'truncated',
                code: error.code,
                message: getErrorMessage(error),
            };
            currentOutcome = outcome;
            declined = { outcome, error };
            return { ok: false as const, outcome, error };
        }
        return null;
    }

    const runOnDerivedView = async <T>(
        view: IPdfDerivedView,
        operation: (effectivePdfPath: string, trackProof: (proof: Promise<boolean>) => void) => Promise<T>,
        signal: AbortSignal | undefined,
    ): Promise<
        { ok: true; value: T; outcome: TPdfEncryptedAccessOutcome } | { ok: false; outcome: TPdfEncryptedDeclinedOutcome; error: unknown }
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
            return { ok: true, value, outcome: currentOutcome };
        } catch (error) {
            const failure = handleOperationFailure(error, signal);
            if (failure) {
                return failure;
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
                currentOutcome = { kind: 'canceled', code: 'CANCELED', message: abortErr.message };
                throw abortErr;
            }
            if (derivedView !== null) {
                return runOnDerivedView(derivedView, operation, signal);
            }
            if (declined !== null) {
                await assertSourceUnchanged();
                return { ok: false, ...declined };
            }

            await ensureInitialWitness();
            await assertSourceUnchanged();
            try {
                const value = await operation(options.sourcePath, () => undefined);
                await assertSourceUnchanged();
                currentOutcome = { kind: 'plain' };
                return { ok: true, value, outcome: currentOutcome };
            } catch (error) {
                const failure = handleOperationFailure(error, signal);
                if (failure) {
                    return failure;
                }
                if (hasNativeErrorCode(error) && error.code === 'encrypted') {
                    const decrypted = await ensureDecryptedView(signal, runOptions?.brokerRun);
                    if (!decrypted.ok) {
                        return { ok: false, outcome: decrypted.outcome, error: decrypted.error };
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

function runEngineScanCleanupPageOps(...args: Parameters<TScanCleanupRunPageOps>): ReturnType<TScanCleanupRunPageOps>;
async function runEngineScanCleanupPageOps(_wasmPath: string, request: unknown, options?: { signal?: AbortSignal }): Promise<unknown> {
    if (!isRecord(request) || typeof request.kind !== 'string') {
        throw new Error('Invalid sourceDpiDetection page-ops request');
    }
    const signal = options?.signal;
    if (request.kind === 'closeScanCleanupSession') {
        return { closed: true };
    }
    if (request.kind === 'pageSizes' && typeof request.inputPath === 'string' && typeof request.outputPath === 'string') {
        await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'readPageSizesSidecar',
                    afterPage: request.metadataOnly === true ? 1 : 0,
                },
            },
            [request.inputPath],
            { outputPath: request.outputPath, signal },
        );
        return { written: true };
    }
    if (request.kind === 'inspectScanCleanupPdf' && typeof request.inputPath === 'string' && isRecord(request.selector)) {
        const { selector } = request;
        const pages =
            selector.kind === 'pages' && Array.isArray(selector.pages)
                ? selector.pages.filter((page) => typeof page === 'number')
                : undefined;
        const rangePayload =
            selector.kind === 'range' && typeof selector.first === 'number' && typeof selector.last === 'number'
                ? `range:${String(selector.first)}:${String(selector.last)}`
                : undefined;
        const { report } = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'inspectScanCleanupPdfFile',
                    afterPage: 0,
                    ...(pages === undefined ? {} : { pages }),
                    ...(rangePayload === undefined ? {} : { payload: rangePayload }),
                },
            },
            [request.inputPath],
            { signal },
        );
        if (!isRecord(report.data)) {
            throw new Error('Native inspectScanCleanupPdfFile returned an invalid response');
        }
        return report.data;
    }
    throw new Error(`Unsupported sourceDpiDetection page-ops request kind: ${request.kind}`);
}

function resolveElectronPageOpsWasmPath(options?: IDetectSourceDpiOptions): IDetectSourceDpiOptions {
    return { pdfPageOpsBinary: options?.pdfPageOpsBinary ?? 'evb-engine' };
}

function createBrokerBoundRunPageOps(
    _brokerRun: IJobBrokerRunContext | undefined,
    runPageOps?: TScanCleanupRunPageOps,
    extraProofSink?: (proof: Promise<boolean>) => void,
): TScanCleanupRunPageOps {
    const run = runPageOps ?? runEngineScanCleanupPageOps;
    if (extraProofSink === undefined) {
        return run;
    }
    return (wasmPath, request, options) =>
        run(wasmPath, request, {
            ...options,
            onTerminationProof: (proof) => {
                extraProofSink(proof);
                options?.onTerminationProof?.(proof);
            },
        });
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
    runPageOps?: TScanCleanupRunPageOps,
    brokerRun?: IJobBrokerRunContext,
    options?: IElectronDetectSourceDpiOptions,
): Promise<ISourceDpiDetectionResult> {
    const coreOptions = resolveElectronPageOpsWasmPath(options);
    const ownedScope =
        options?.decryptScope === undefined
            ? createPdfJobDecryptScope({
                  sourcePath: pdfPath,
                  ...(options?.sourceWitness === undefined ? {} : { sourceWitness: options.sourceWitness }),
                  ...(options?.scratchRoot === undefined ? {} : { scratchRoot: options.scratchRoot }),
                  ...(options?.ownerId === undefined ? {} : { ownerId: options.ownerId }),
                  ...(brokerRun === undefined ? {} : { brokerRun }),
                  ...(coreOptions?.pdfPageOpsBinary === undefined ? {} : { pageOpsBinaryPath: coreOptions.pdfPageOpsBinary }),
                  ...(options?.createDerivedView === undefined ? {} : { createDerivedView: options.createDerivedView }),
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
                    createBrokerBoundRunPageOps(brokerRun, runPageOps, trackProof),
                    coreOptions,
                ),
            {
                ...(signal === undefined ? {} : { signal }),
                ...(brokerRun === undefined ? {} : { brokerRun }),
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
