import type { TPdfViewMode, TPrintOrientation } from '@contracts/shared';
import { BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS, type IBrowserPageOpsWorkerResultMap } from '@contracts/browserPageOpsWorker';
import { PDF_PRINT_LAYOUT_REPORT_SCHEMA } from '@contracts/documentsPlatformFeatureSchemas';
import type { IInspectPdfOptimizeReport } from '@contracts/browserPageOpsWriters';
import {
    blobToUint8Array,
    getBrowserEngineErrorCode,
    isBrowserQuotaExceededError,
    runBrowserFingerprint,
    runBrowserPdfOperation,
    toPdfBlob,
} from '@app/platform/browser-api/browserPdfOperation';
import { isBrowserPageOpsWasmFailure, requireBrowserPageOpsWasmResult } from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import {
    runBrowserPageOpsWorkerRequest,
    type IRunBrowserPageOpsWorkerRequestOptions,
} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import { PdfPageOpsCapabilityError } from '@contracts/pageOpsErrors';
import { getErrorMessage } from '@app/utils/error';
import { isAbortError } from '@contracts/isAbortError';
import * as v from 'valibot';

type TWriterResult<K extends 'printLayout' | 'printAppearances' | 'inspectPdfOptimize' | 'sha256SourceFile'> = Exclude<
    IBrowserPageOpsWorkerResultMap[K],
    { status: 'failed' }
>;

type TPassOptions = Pick<IRunBrowserPageOpsWorkerRequestOptions, 'signal' | 'timeoutMs' | 'requireWorker'>;

function toCapabilityError(operation: string, error: unknown): never {
    if (isAbortError(error) || isBrowserQuotaExceededError(error) || error instanceof PdfPageOpsCapabilityError) {
        throw error;
    }
    const code = getBrowserEngineErrorCode(error);
    throw new PdfPageOpsCapabilityError(code === 'too-large' ? 'too-large' : 'native-failure', getErrorMessage(error), {
        operation,
    });
}

export async function layoutPdfForPrint(
    data: Uint8Array,
    options: {
        pageNumbers?: number[] | undefined;
        viewMode: TPdfViewMode;
        orientation: TPrintOrientation;
        signal?: AbortSignal;
    },
): Promise<TWriterResult<'printLayout'>> {
    try {
        const result = await runBrowserPdfOperation(
            {
                operation: 'printLayoutFile',
                pages: options.pageNumbers ?? [],
                payload: `${options.viewMode} ${options.orientation}`,
            },
            [toPdfBlob(data)],
            options.signal ? { signal: options.signal } : undefined,
        );
        const report = v.parse(PDF_PRINT_LAYOUT_REPORT_SCHEMA, result.report.data, { abortEarly: true });
        return {
            data: result.output ? await blobToUint8Array(result.output) : new Uint8Array(data),
            pageCount: result.report.pageCount,
            report,
        };
    } catch (error) {
        toCapabilityError('print layout', error);
    }
}

/**
 * Runs the appearance-only print pass over `source` through `evb-engine` and returns
 * either the original Blob (no-op append: `output === null`) or the engine's full output Blob.
 */
export async function preparePdfPrintAppearances(
    source: Blob,
    options: { signal?: AbortSignal } = {},
): Promise<{
    blob: Blob;
    pageCount: number;
    report: TWriterResult<'printAppearances'>['report'];
    changed: boolean;
}> {
    try {
        const result = await runBrowserPdfOperation(
            {
                operation: 'printLayoutFile',
                pages: [],
                payload: 'single auto',
            },
            [source],
            options.signal ? { signal: options.signal } : undefined,
        );
        const report = v.parse(PDF_PRINT_LAYOUT_REPORT_SCHEMA, result.report.data, { abortEarly: true });
        const changed = result.output !== null;
        return {
            blob: result.output ?? source,
            pageCount: result.report.pageCount,
            report,
            changed,
        };
    } catch (error) {
        toCapabilityError('print appearances', error);
    }
}

/** The document's page count, read from its page tree by range. */
export async function readPdfPageCount(source: Blob, options: Pick<TPassOptions, 'signal'> = {}): Promise<number> {
    try {
        const result = await runBrowserPdfOperation(
            { operation: 'readPageSizes' },
            [source],
            options.signal ? { signal: options.signal } : undefined,
        );
        const parsed = v.parse(BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.readPageSizes, result.report.data, { abortEarly: true });
        if (isBrowserPageOpsWasmFailure(parsed)) {
            throw new PdfPageOpsCapabilityError(parsed.error.code === 'too-large' ? 'too-large' : 'native-failure', parsed.error.message, {
                operation: 'page count',
            });
        }
        return parsed.pageCount;
    } catch (error) {
        toCapabilityError('page count', error);
    }
}

export function inspectPdfOptimize(source: Blob, options: Omit<TPassOptions, 'requireWorker'> = {}): Promise<IInspectPdfOptimizeReport> {
    return requireBrowserPageOpsWasmResult('optimize inspection', () =>
        runBrowserPageOpsWorkerRequest('inspectPdfOptimize', { source }, { ...options, requireWorker: true }),
    );
}

/** The plain SHA-256 and byte length of `source` via the engine's `fingerprint` job. */
export async function sha256PdfSourceFile(
    source: Blob,
    options: Omit<TPassOptions, 'requireWorker'> & Pick<IRunBrowserPageOpsWorkerRequestOptions, 'onEngineIdentity'> = {},
): Promise<TWriterResult<'sha256SourceFile'>> {
    try {
        return await runBrowserFingerprint(source, options.signal);
    } catch (error) {
        toCapabilityError('source hashing', error);
    }
}

/**
 * Output PDFs appended in document order, then joined once by `mergePages`
 * through `evb-engine`.
 */
export function createOrderedPdfMerge(options: {
    signal: AbortSignal;
    onEngineIdentity?: (sha256: string) => void;
    admissionPriority?: IRunBrowserPageOpsWorkerRequestOptions['admissionPriority'];
    createError: (reason: string, code?: string) => Error;
}) {
    let firstPage: Uint8Array | null = null;
    let sources: Blob[] | null = null;
    let count = 0;
    const take = () => {
        const taken = sources ?? (firstPage === null ? [] : [toPdfBlob(firstPage)]);
        firstPage = null;
        sources = null;
        count = 0;
        return taken;
    };
    const runMerge = async (mergeSources: Blob[], output: string | null) => {
        let result;
        try {
            result = await runBrowserPdfOperation({ operation: 'mergePages' }, mergeSources, {
                signal: options.signal,
                ...(output !== null ? { outputPath: output } : {}),
            });
        } catch (error) {
            if (isAbortError(error) || isBrowserQuotaExceededError(error)) {
                throw error;
            }
            throw options.createError(getErrorMessage(error), getBrowserEngineErrorCode(error));
        }
        if (output === null) {
            if (!result.output) {
                throw options.createError('the merge returned no bytes');
            }
            return blobToUint8Array(result.output);
        }
        return undefined;
    };
    const merge = async (): Promise<Uint8Array | null> => {
        if (count === 0) {
            return null;
        }
        if (sources === null) {
            const single = firstPage;
            take();
            return single;
        }
        return (await runMerge(take(), null))!;
    };
    return {
        append(pdf: Uint8Array) {
            if (count === 0) {
                firstPage = pdf;
            } else if (sources === null) {
                sources = [toPdfBlob(firstPage!), toPdfBlob(pdf)];
                firstPage = null;
            } else {
                sources.push(toPdfBlob(pdf));
            }
            count += 1;
            return count;
        },
        get count() {
            return count;
        },
        merge,
        async mergeInto(output: string | null): Promise<Uint8Array | undefined> {
            if (count === 0) {
                throw options.createError('no page was appended');
            }
            if (output === null) {
                return (await merge())!;
            }
            await runMerge(take(), output);
            return undefined;
        },
    };
}
