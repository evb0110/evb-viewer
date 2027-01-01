import type { TPdfViewMode, TPrintOrientation } from '@contracts/shared';
import { PDF_PRINT_LAYOUT_REPORT_SCHEMA } from '@contracts/documentsPlatformFeatureSchemas';
import {
    blobToUint8Array,
    getBrowserEngineErrorCode,
    runBrowserPdfOperation,
    toPdfBlob,
} from '@app/platform/browser-api/browserPdfOperation';
import { PdfPageOpsCapabilityError } from '@contracts/pageOpsErrors';
import { getErrorMessage } from '@app/utils/error';
import { isStorageQuotaError } from '@app/utils/storageQuotaError';
import { isAbortError } from '@contracts/isAbortError';
import * as v from 'valibot';

type TPrintLayoutReport = v.InferOutput<typeof PDF_PRINT_LAYOUT_REPORT_SCHEMA>;

function toCapabilityError(operation: string, error: unknown): never {
    if (isAbortError(error) || isStorageQuotaError(error) || error instanceof PdfPageOpsCapabilityError) {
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
): Promise<{
    data: Uint8Array;
    pageCount: number;
    report: TPrintLayoutReport;
}> {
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
    report: TPrintLayoutReport;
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
