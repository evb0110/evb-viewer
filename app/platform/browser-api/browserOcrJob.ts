import { assertNever } from '@contracts/assertNever';
import type { TDocumentRef } from '@contracts/documentRef';
import { storeEngineResult, type IEngineHold } from '@contracts/engine';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type {
    IOcrDiagnostic,
    IOcrModelDownloadProgress,
    IOcrProgress,
    IOcrSearchablePdfOptions,
    TOcrProgressPhase,
    TOcrSearchablePdfPages,
} from '@contracts/electronApiOcr';
import { isAbortError } from '@contracts/isAbortError';
import {
    buildEngineOcrOptions,
    filterValidOcrModelCodes,
    getOcrPageSelectionCount,
    parseValidOcrSha256,
    toOcrDiagnostics,
} from '@contracts/ocrJob';
import { type TOcrModelCode, withOcrModelSublanguages } from '@contracts/ocrLanguages';
import { assertOcrPageSelectionWithinDocument } from '@contracts/ocrRequestValidation';
import {
    BrowserOcrModelError,
    ensureBrowserOcrModel,
    isBrowserOcrStorageFullError,
    readCachedOcrModel,
    repairAndroidOcrModel,
} from '@app/platform/browser-api/browserOcrModels';
import { openBrowserPdfRevision } from '@app/platform/browser-api/browserPdfRevision';
import { runBrowserEngine } from './runBrowserEngine';
import { BROWSER_DOCUMENT_CHUNK_SIZE, browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { sha256Hex } from '@app/platform/browser/browserStagedArtifact';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';
import { resolvePerformanceProfile } from '@app/utils/performanceProfile';
import { isInstalledAndroidApp } from '@app/platform/androidShell';

export interface IBrowserOcrJobInput {
    sourceRef: TDocumentRef;
    /** The normalized selection; the engine validates and selects pages against the pinned document. */
    selection: TOcrSearchablePdfPages;
    options: IOcrSearchablePdfOptions;
    signal: AbortSignal;
    emit: (progress: Omit<IOcrProgress, 'requestId'>) => void;
}

export type TBrowserOcrStagedOutput =
    | {
          kind: 'append';
          /** Lease of the incremental text layer appended to the document's file, uncommitted. */
          lease: string;
      }
    | {
          kind: 'document';
          /** Transient stored document holding a full rewritten searchable PDF until commit or discard. */
          stagedRef: TDocumentRef;
      };

export type TBrowserOcrJobOutcome =
    | {
          kind: 'written';
          stage: TBrowserOcrStagedOutput;
          /** The host's own copy of the result, kept until the result is applied or not wanted. */
          hold?: IEngineHold | undefined;
          sha256: string;
          sourceRevisionToken: TDocumentRevisionToken;
          errors: string[];
          diagnostics: IOcrDiagnostic[];
          /** Errors and diagnostics dropped past the job's collector bound. */
          omittedCount: number;
      }
    | {
          kind: 'nothing-written';
          targeted: boolean;
          errors: string[];
          diagnostics: IOcrDiagnostic[];
          omittedCount: number;
      };

/** A failure the workspace explains in the user's language, by its code. */
export class BrowserOcrJobError extends Error {
    public readonly code: 'OCR_MODEL_DOWNLOAD_FAILED' | 'OCR_STORAGE_QUOTA_EXCEEDED';

    public constructor(code: 'OCR_MODEL_DOWNLOAD_FAILED' | 'OCR_STORAGE_QUOTA_EXCEEDED', message: string) {
        super(message);
        this.name = 'BrowserOcrJobError';
        this.code = code;
    }
}

const MIN_BROWSER_OCR_PREP_CONCURRENCY = 2;
const MAX_BROWSER_OCR_PREP_CONCURRENCY = 4;
const APPEND_PREFIX_SAMPLE_BYTES = 4096;
const TRANSIENT_OCR_PDF_OUTPUT = {
    mimeType: 'application/pdf',
    saveKind: 'pdf',
    kind: 'output',
    retention: 'transient',
} as const;

/**
 * Bounds browser OCR model downloads to 2–4 concurrent tasks:
 * 2 on constrained/low-memory hosts (mobile, low tier, <= 4 GiB, or <= 4 cores),
 * scaling up to 4 on higher-tier hosts to prevent memory and connection spikes.
 */
export function resolveBrowserOcrPrepConcurrency(environment?: {
    mobile?: boolean;
    lowMemory?: boolean;
    deviceMemory?: number | undefined;
    hardwareConcurrency?: number | undefined;
}): number {
    const profile = environment ? undefined : resolvePerformanceProfile();
    const mobile = environment?.mobile ?? profile?.mobile ?? false;
    const lowMemory = environment?.lowMemory ?? profile?.lowMemory ?? false;
    const deviceMemory =
        environment && 'deviceMemory' in environment
            ? environment.deviceMemory
            : typeof navigator === 'undefined'
              ? undefined
              : (navigator as Navigator & { deviceMemory?: number }).deviceMemory;
    const cores =
        environment && 'hardwareConcurrency' in environment
            ? (environment.hardwareConcurrency ?? 2)
            : typeof navigator === 'undefined'
              ? 2
              : navigator.hardwareConcurrency || 2;
    const hasPositiveDeviceMemory = typeof deviceMemory === 'number' && Number.isFinite(deviceMemory) && deviceMemory > 0;
    const hasExplicitHighDeviceMemory = hasPositiveDeviceMemory && deviceMemory > 4;
    if ((mobile && !hasExplicitHighDeviceMemory) || lowMemory || (hasPositiveDeviceMemory && deviceMemory <= 4) || cores <= 4) {
        return MIN_BROWSER_OCR_PREP_CONCURRENCY;
    }
    return Math.min(MAX_BROWSER_OCR_PREP_CONCURRENCY, Math.max(MIN_BROWSER_OCR_PREP_CONCURRENCY, Math.floor(cores / 2)));
}

function throwIfAborted(signal: AbortSignal) {
    if (signal.aborted) {
        throw signal.reason instanceof Error ? signal.reason : new DOMException('OCR was canceled', 'AbortError');
    }
}

function bytesEqual(left: Uint8Array, right: Uint8Array) {
    if (left.byteLength !== right.byteLength) {
        return false;
    }
    for (let index = 0; index < left.byteLength; index += 1) {
        if (left[index] !== right[index]) {
            return false;
        }
    }
    return true;
}

async function isIncrementalAppendOnSource(source: Blob, output: Blob, signal: AbortSignal): Promise<boolean> {
    const base = source.size;
    if (base <= 0 || output.size <= base) {
        return false;
    }
    const sampleLength = Math.min(APPEND_PREFIX_SAMPLE_BYTES, base);
    const [sourceHead, outputHead] = await Promise.all([
        awaitWithAbort(source.slice(0, sampleLength).arrayBuffer(), signal),
        awaitWithAbort(output.slice(0, sampleLength).arrayBuffer(), signal),
    ]);
    if (!bytesEqual(new Uint8Array(sourceHead), new Uint8Array(outputHead))) {
        return false;
    }
    if (base <= sampleLength) {
        return true;
    }
    const [sourceTail, outputTail] = await Promise.all([
        awaitWithAbort(source.slice(base - sampleLength, base).arrayBuffer(), signal),
        awaitWithAbort(output.slice(base - sampleLength, base).arrayBuffer(), signal),
    ]);
    return bytesEqual(new Uint8Array(sourceTail), new Uint8Array(outputTail));
}

async function sha256OfBlob(blob: Blob, signal: AbortSignal) {
    const buffer = await awaitWithAbort(blob.arrayBuffer(), signal);
    throwIfAborted(signal);
    return sha256Hex(new Uint8Array(buffer));
}

function readAndroidCorruptModelCode(error: unknown, candidates: readonly TOcrModelCode[]): TOcrModelCode | null {
    if (!(error instanceof Error) || !('code' in error) || error.code !== 'model-corrupt') {
        return null;
    }
    return candidates.find((code) => code === error.message) ?? null;
}

function toBrowserModelError(error: unknown, signal: AbortSignal): unknown {
    if (signal.aborted || isAbortError(error)) {
        return error;
    }
    if (isBrowserOcrStorageFullError(error)) {
        return new BrowserOcrJobError('OCR_STORAGE_QUOTA_EXCEEDED', getErrorMessage(error));
    }
    return new BrowserOcrJobError('OCR_MODEL_DOWNLOAD_FAILED', getErrorMessage(error));
}

/**
 * One browser/Android OCR job:
 * 1. Preflight via `runBrowserEngine` with `selectOnly: true` to discover which
 *    pages need OCR and which models are needed without downloading models for
 *    skipped pages.
 * 2. Download/verify required models (failing the job on failure) and eligible
 *    optional early-print models (isolated so an optional download failure
 *    never fails the job).
 * 3. Run the shared Rust `evb-engine` `ocr` job (`[source]` on installed
 *    Android where the native service stages models by name, `[source,
 *    ...modelBlobs]` on Web).
 * 4. Stage the resulting searchable PDF on the pinned document revision.
 */
export async function runBrowserOcrJob(input: IBrowserOcrJobInput): Promise<TBrowserOcrJobOutcome> {
    const { signal, emit } = input;
    let totalPages = getOcrPageSelectionCount(input.selection);
    let processedCount = 0;

    const stage = (phase: TOcrProgressPhase, extra: Partial<IOcrProgress> = {}) => {
        emit({
            currentPage: 0,
            processedCount,
            totalPages,
            phase,
            status: 'running',
            ...extra,
        });
    };

    stage('preparing');
    const pinnedSource = await openBrowserPdfRevision(input.sourceRef);
    throwIfAborted(signal);

    // Preflight skips model downloads when existing text already satisfies every selected page.
    const preflightOptions = buildEngineOcrOptions(input.selection, input.options, [], { selectOnly: true });
    const preflight = await pinnedSource.withBlob(
        (source) => runBrowserEngine<'ocr'>({ kind: 'ocr', options: preflightOptions }, [source], { signal }),
        signal,
    );
    throwIfAborted(signal);
    await pinnedSource.assertCurrent();

    if (preflight.report.pageCount > 0) {
        assertOcrPageSelectionWithinDocument(input.selection, preflight.report.pageCount);
    }

    const preflightDiagnostics = toOcrDiagnostics(preflight.report.diagnostics);
    if (preflight.report.outcome === 'no-pages-to-process') {
        return {
            kind: 'nothing-written',
            targeted: false,
            errors: [...preflight.report.errors],
            diagnostics: preflightDiagnostics,
            omittedCount: preflight.report.omittedCount,
        };
    }
    if (preflight.report.outcome === 'no-text-recognized') {
        return {
            kind: 'nothing-written',
            targeted: true,
            errors: [...preflight.report.errors],
            diagnostics: preflightDiagnostics,
            omittedCount: preflight.report.omittedCount,
        };
    }
    if (preflight.report.outcome === 'failed') {
        return {
            kind: 'nothing-written',
            targeted: true,
            errors: preflight.report.errors.length > 0 ? [...preflight.report.errors] : ['No page was recognized'],
            diagnostics: preflightDiagnostics,
            omittedCount: preflight.report.omittedCount,
        };
    }

    if (preflight.report.requestedPages > 0) {
        totalPages = preflight.report.requestedPages;
    }

    const neededModels = withOcrModelSublanguages(filterValidOcrModelCodes(preflight.report.neededModels));
    const neededModelSet = new Set<TOcrModelCode>(neededModels);
    const optionalModels = filterValidOcrModelCodes(preflight.report.optionalModels).filter((code) => !neededModelSet.has(code));

    const maxConcurrentDownloads = Math.max(1, Math.floor(resolveBrowserOcrPrepConcurrency()));
    let runningDownloads = 0;
    const waitingDownloads: Array<() => void> = [];
    let focusedDownload: symbol | null = null;
    const activeDownloads = new Map<symbol, { code: TOcrModelCode; progress: IOcrModelDownloadProgress }>();

    const acquireDownloadSlot = async (downloadSignal: AbortSignal) => {
        throwIfAborted(downloadSignal);
        if (runningDownloads < maxConcurrentDownloads) {
            runningDownloads += 1;
            return;
        }
        await new Promise<void>((resolve, reject) => {
            const onAbort = () => {
                const index = waitingDownloads.indexOf(grant);
                if (index >= 0) {
                    waitingDownloads.splice(index, 1);
                }
                reject(downloadSignal.reason instanceof Error ? downloadSignal.reason : new DOMException('OCR was canceled', 'AbortError'));
            };
            const grant = () => {
                downloadSignal.removeEventListener('abort', onAbort);
                runningDownloads += 1;
                resolve();
            };
            waitingDownloads.push(grant);
            downloadSignal.addEventListener('abort', onAbort, { once: true });
        });
    };

    const releaseDownloadSlot = () => {
        runningDownloads -= 1;
        const next = waitingDownloads.shift();
        if (next) {
            next();
        }
    };

    const ensureSingleModelBounded = async (code: TOcrModelCode, downloadSignal: AbortSignal) => {
        await acquireDownloadSlot(downloadSignal);
        const token = Symbol(code);
        try {
            await ensureBrowserOcrModel(code, {
                signal: downloadSignal,
                onProgress: (modelDownload) => {
                    activeDownloads.set(token, { code, progress: modelDownload });
                    if (focusedDownload === null) {
                        focusedDownload = token;
                    }
                    if (focusedDownload === token) {
                        stage('model-prep', {
                            languageCode: code,
                            modelDownload,
                        });
                    }
                },
            });
        } finally {
            releaseDownloadSlot();
            activeDownloads.delete(token);
            if (focusedDownload === token) {
                const nextEntry = activeDownloads.entries().next().value;
                if (nextEntry) {
                    focusedDownload = nextEntry[0];
                    if (!signal.aborted && !downloadSignal.aborted) {
                        stage('model-prep', {
                            languageCode: nextEntry[1].code,
                            modelDownload: nextEntry[1].progress,
                        });
                    }
                } else {
                    focusedDownload = null;
                }
            }
        }
    };

    if (neededModels.length > 0) {
        stage('model-prep', { languageCode: neededModels[0] });
        const localAbort = new AbortController();
        const requiredSignal = AbortSignal.any([signal, localAbort.signal]);
        let firstError: unknown;
        let hasError = false;
        await Promise.all(
            neededModels.map(async (code) => {
                try {
                    await ensureSingleModelBounded(code, requiredSignal);
                } catch (error) {
                    if (!hasError) {
                        hasError = true;
                        firstError = error;
                        localAbort.abort(error);
                    }
                }
            }),
        );
        throwIfAborted(signal);
        if (hasError) {
            throw toBrowserModelError(firstError, signal);
        }
    }

    const readyOptionalModels: TOcrModelCode[] = [];
    if (optionalModels.length > 0) {
        const optionalResults = await Promise.all(
            optionalModels.map(async (code) => {
                try {
                    await ensureSingleModelBounded(code, signal);
                    return code;
                } catch (error) {
                    if (signal.aborted || isAbortError(error)) {
                        throw error;
                    }
                    BrowserLogger.warn('ocr', 'Optional early-print OCR model unavailable; continuing without it', {
                        code,
                        error: getErrorMessage(error),
                    });
                    return null;
                }
            }),
        );
        throwIfAborted(signal);
        for (const code of optionalResults) {
            if (code !== null) {
                readyOptionalModels.push(code);
            }
        }
    }

    const androidNative = isInstalledAndroidApp();
    let readyModels: TOcrModelCode[];
    const modelBlobs: Blob[] = [];

    if (androidNative) {
        // Android's native engine service resolves and stages verified models by name.
        readyModels = [...neededModels, ...readyOptionalModels];
    } else {
        readyModels = [];
        for (const code of neededModels) {
            try {
                const bytes = await readCachedOcrModel(code, signal);
                throwIfAborted(signal);
                readyModels.push(code);
                modelBlobs.push(new Blob([bytes], { type: 'application/octet-stream' }));
            } catch (error) {
                throw toBrowserModelError(error, signal);
            }
        }
        for (const code of readyOptionalModels) {
            try {
                const bytes = await readCachedOcrModel(code, signal);
                throwIfAborted(signal);
                readyModels.push(code);
                modelBlobs.push(new Blob([bytes], { type: 'application/octet-stream' }));
            } catch (error) {
                if (signal.aborted || isAbortError(error)) {
                    throw error;
                }
                BrowserLogger.warn('ocr', 'Cached optional early-print OCR model could not be read; continuing without it', {
                    code,
                    error: getErrorMessage(error),
                });
            }
        }
    }

    const retriedAndroidModels = new Set<TOcrModelCode>();
    const runOcrEngine = async () => {
        for (;;) {
            stage('processing');
            const runOptions = buildEngineOcrOptions(input.selection, input.options, readyModels);
            try {
                return await pinnedSource.withBlob(
                    (source) =>
                        runBrowserEngine<'ocr'>({ kind: 'ocr', options: runOptions }, androidNative ? [source] : [source, ...modelBlobs], {
                            signal,
                            hold: true,
                            onProgress: (completed, total) => {
                                const effectiveTotal = total > 0 ? total : totalPages;
                                totalPages = effectiveTotal;
                                processedCount = Math.min(Math.max(0, completed), effectiveTotal);
                                emit({
                                    currentPage: processedCount,
                                    processedCount,
                                    totalPages: effectiveTotal,
                                    phase: 'processing',
                                    ...(effectiveTotal > 0 ? { phaseProgress: Math.round((processedCount / effectiveTotal) * 100) } : {}),
                                    status: 'running',
                                });
                            },
                        }),
                    signal,
                );
            } catch (error) {
                const corruptCode = androidNative ? readAndroidCorruptModelCode(error, readyModels) : null;
                if (!corruptCode || signal.aborted || isAbortError(error)) {
                    throw error;
                }
                const repeated = retriedAndroidModels.has(corruptCode);
                retriedAndroidModels.add(corruptCode);
                try {
                    if (repeated) {
                        throw new BrowserOcrModelError(`The stored OCR model ${corruptCode} is damaged; it will be downloaded again`, true);
                    }
                    stage('model-prep', { languageCode: corruptCode });
                    await repairAndroidOcrModel(corruptCode, {
                        signal,
                        onProgress: (modelDownload) => stage('model-prep', { languageCode: corruptCode, modelDownload }),
                    });
                    throwIfAborted(signal);
                } catch (repairError) {
                    if (signal.aborted || isAbortError(repairError)) {
                        throw repairError;
                    }
                    if (!neededModelSet.has(corruptCode)) {
                        BrowserLogger.warn('ocr', 'Damaged optional early-print OCR model could not be repaired; continuing without it', {
                            code: corruptCode,
                            error: getErrorMessage(repairError),
                        });
                        readyModels = readyModels.filter((code) => code !== corruptCode);
                        continue;
                    }
                    throw toBrowserModelError(repairError, signal);
                }
            }
        }
    };
    const { output, report, hold } = await runOcrEngine();
    if (report.outcome !== 'written') {
        await hold?.release('discard');
    }
    // The document may have changed since: the result then fits only the old version, and its host offers it separately.
    return storeEngineResult(hold, signal, async (): Promise<TBrowserOcrJobOutcome> => {
        throwIfAborted(signal);
        await pinnedSource.assertCurrent();

        const diagnostics = toOcrDiagnostics(report.diagnostics);
        switch (report.outcome) {
            case 'no-pages-to-process':
                return {
                    kind: 'nothing-written',
                    targeted: false,
                    errors: [...report.errors],
                    diagnostics,
                    omittedCount: report.omittedCount,
                };
            case 'no-text-recognized':
                return {
                    kind: 'nothing-written',
                    targeted: true,
                    errors: [...report.errors],
                    diagnostics,
                    omittedCount: report.omittedCount,
                };
            case 'failed':
                return {
                    kind: 'nothing-written',
                    targeted: true,
                    errors: report.errors.length > 0 ? [...report.errors] : ['No page was recognized'],
                    diagnostics,
                    omittedCount: report.omittedCount,
                };
            case 'selected':
                throw new Error('OCR engine returned selection-only outcome');
            case 'recognized':
                throw new Error('OCR engine wrote no searchable PDF');
            case 'written': {
                if (!output) {
                    throw new Error('OCR engine did not return a searchable PDF');
                }
                stage('merging');
                throwIfAborted(signal);
                const sha256 = parseValidOcrSha256(report.resultSha256) ?? (await sha256OfBlob(output, signal));
                throwIfAborted(signal);

                const incremental = await isIncrementalAppendOnSource(pinnedSource.getBlob(), output, signal);
                throwIfAborted(signal);

                if (incremental) {
                    const expectedBase = pinnedSource.size;
                    const lease = await browserDocumentStore.stageAppend(input.sourceRef, pinnedSource.token, async (file, base) => {
                        if (base !== expectedBase || output.size <= base) {
                            return null;
                        }
                        for (let offset = base; offset < output.size; offset += BROWSER_DOCUMENT_CHUNK_SIZE) {
                            throwIfAborted(signal);
                            const end = Math.min(offset + BROWSER_DOCUMENT_CHUNK_SIZE, output.size);
                            const chunk = new Uint8Array(await awaitWithAbort(output.slice(offset, end).arrayBuffer(), signal));
                            throwIfAborted(signal);
                            await file.writeAt(offset, chunk);
                        }
                        throwIfAborted(signal);
                        return output.size;
                    });
                    if (signal.aborted) {
                        if (lease !== null) {
                            await browserDocumentStore.discardAppend(input.sourceRef, lease).catch(() => undefined);
                        }
                        throwIfAborted(signal);
                    }
                    if (lease !== null) {
                        return {
                            kind: 'written',
                            stage: { kind: 'append', lease },
                            hold,
                            sha256,
                            sourceRevisionToken: pinnedSource.token,
                            errors: [...report.errors],
                            diagnostics,
                            omittedCount: report.omittedCount,
                        };
                    }
                }

                const stagedRef = await browserDocumentStore.createStoredDocument(getBrowserDocumentFileName(input.sourceRef), output, {
                    ...TRANSIENT_OCR_PDF_OUTPUT,
                    memoryFallback: !(await browserDocumentStore.keepsFiles()),
                });
                if (signal.aborted) {
                    await browserDocumentStore.remove(stagedRef).catch(() => undefined);
                    throwIfAborted(signal);
                }
                return {
                    kind: 'written',
                    stage: { kind: 'document', stagedRef },
                    hold,
                    sha256,
                    sourceRevisionToken: pinnedSource.token,
                    errors: [...report.errors],
                    diagnostics,
                    omittedCount: report.omittedCount,
                };
            }
            default:
                return assertNever(report.outcome);
        }
    });
}
