import { isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import { dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolvePdfPageOpsWasmPath } from '@node-runtime/pdfPageOpsHost';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { runDesktopQpdfWasm } from '@electron/native-tools/qpdfWasmWorkerClient';
import type { IJobBrokerRunContext, TTerminationProofSink } from '@electron/resources/jobBroker';
import { runtimeConfig } from '@electron/runtimeConfig';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import { parseQpdfPageCount, QPDF_SUCCESS_EXIT_CODES } from '@pdf-core/qpdfCommands';

export const QPDF_TIMEOUT_MS = 2 * 60 * 1000;
export const QPDF_OUTPUT_SUCCESS_EXIT_CODES = QPDF_SUCCESS_EXIT_CODES;

const __dirname = dirname(fileURLToPath(import.meta.url));
const isPackaged = __dirname.includes('app.asar');
const PAGE_OPS_PAGE_COUNT_COMMAND_LABEL = 'evb-pdf-page-ops(page-count)';
const PAGE_OPS_TIMEOUT_PATTERN = /timed out after \d+ms$/u;

export interface IPdfPageCountOptions {
    signal?: AbortSignal;
    cancelGroup?: string;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
}

function resolvePageOpsWasmPathForPageCount(): string | null {
    return resolvePdfPageOpsWasmPath({
        currentDir: __dirname,
        ...(runtimeConfig.pdfPageOpsPath === undefined ? {} : { envOverridePath: runtimeConfig.pdfPageOpsPath }),
        isPackaged,
    });
}

async function tryGetPdfPageCountWithPageOps(pdfPath: string, options: IPdfPageCountOptions): Promise<number | null> {
    const wasmPath = resolvePageOpsWasmPathForPageCount();
    if (!wasmPath) {
        return null;
    }
    const document = await runDesktopPageOpsWasm(
        wasmPath,
        { kind: 'readViewerData', inputPath: pdfPath, query: { kind: 'document' } },
        {
            timeoutMs: QPDF_TIMEOUT_MS,
            commandLabel: PAGE_OPS_PAGE_COUNT_COMMAND_LABEL,
            ...(options.signal ? { signal: options.signal } : {}),
            ...(options.cancelGroup ? { cancelGroup: options.cancelGroup } : {}),
            ...(options.brokerRun ? { brokerRun: options.brokerRun } : {}),
            ...(options.onTerminationProof ? { onTerminationProof: options.onTerminationProof } : {}),
        },
    );
    return document.kind === 'document' ? document.pageCount : null;
}

function shouldRethrowPageOpsError(error: unknown, signal?: AbortSignal): boolean {
    if (isWasmIntegrityError(error) || getUnprovenNativeTerminationDetail(error) !== undefined || isAbortError(error) || signal?.aborted) {
        return true;
    }
    return error instanceof Error && PAGE_OPS_TIMEOUT_PATTERN.test(error.message);
}

/**
 * Reads a PDF's page count, preferring the pooled `evb-pdf-page-ops` WASM
 * worker's in-memory document query (the root `/Pages /Count`, as
 * `qpdf --show-npages` reports it) to avoid cold-instantiating a fresh `qpdf`
 * Emscripten module. Falls back to `qpdf` on encrypted, damaged, or
 * non-standard PDFs so exact error and warning-exit semantics stay unchanged.
 */
export async function getPdfPageCount(pdfPath: string, options: IPdfPageCountOptions = {}) {
    if (options.signal?.aborted) {
        throw abortErrorFromSignal(options.signal);
    }

    try {
        const pageCount = await tryGetPdfPageCountWithPageOps(pdfPath, options);
        if (pageCount !== null) {
            return pageCount;
        }
    } catch (error) {
        if (shouldRethrowPageOpsError(error, options.signal)) {
            if (options.signal?.aborted && !isAbortError(error) && getUnprovenNativeTerminationDetail(error) === undefined) {
                throw abortErrorFromSignal(options.signal);
            }
            throw error;
        }
        // Encrypted, damaged, or non-standard PDFs fall back to qpdf below.
    }

    const result = await runDesktopQpdfWasm(
        { command: 'page-count', inputPath: pdfPath },
        {
            timeoutMs: QPDF_TIMEOUT_MS,
            allowedExitCodes: QPDF_OUTPUT_SUCCESS_EXIT_CODES,
            commandLabel: 'qpdf(page-count)',
            ...(options.signal ? { signal: options.signal } : {}),
            ...(options.cancelGroup ? { cancelGroup: options.cancelGroup } : {}),
            ...(options.brokerRun ? { brokerRun: options.brokerRun } : {}),
            ...(options.onTerminationProof ? { onTerminationProof: options.onTerminationProof } : {}),
        },
    );
    const pageCount = parseQpdfPageCount(result.stdout);
    if (pageCount === null) {
        throw new Error('Failed to read PDF page count');
    }

    return pageCount;
}
