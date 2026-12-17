import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { QPDF_TIMEOUT_MS } from '@electron/pdf/pdfPageCount';

// The catalog walk stops at 100,000 outline and page-label nodes.
const PDF_CATALOG_MAX_BYTES = 64 * 1024 * 1024;

interface INativePdfCatalogReadOptions {
    commandLabel: string;
    signal?: AbortSignal;
    cancelGroup?: string;
}

function readCatalog(binaryPath: string, inputPath: string, options: INativePdfCatalogReadOptions) {
    return runDesktopPageOpsWasm(
        binaryPath,
        { kind: 'readCatalog', inputPath },
        {
            timeoutMs: QPDF_TIMEOUT_MS,
            maxResponseBytes: PDF_CATALOG_MAX_BYTES,
            ...options,
        },
    );
}

/**
 * Reads one part of the catalog a document shows. The outline and the page
 * labels are read on their own, so only this part's own failure fails the read.
 */
export async function readNativePdfCatalogPart(
    binaryPath: string,
    inputPath: string,
    part: 'bookmarks' | 'pageLabels',
    options: INativePdfCatalogReadOptions,
): Promise<unknown[]> {
    const catalog = await readCatalog(binaryPath, inputPath, options);
    const value = catalog[part];
    if (!Array.isArray(value)) {
        const error = catalog[`${part}Error`];
        throw new Error(typeof error === 'string' ? error : `Native PDF catalog read returned no ${part}`);
    }
    return value as unknown[];
}

export async function readNativePdfOpeningPageIndex(
    binaryPath: string,
    inputPath: string,
    options: INativePdfCatalogReadOptions,
): Promise<number | null> {
    const catalog = await readCatalog(binaryPath, inputPath, options);
    if (typeof catalog.openingPageIndexError === 'string') {
        throw new Error(catalog.openingPageIndexError);
    }
    const value = catalog.openingPageIndex;
    if (value === undefined || value === null) {
        return null;
    }
    if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0) {
        throw new Error('Native PDF catalog read returned an invalid openingPageIndex');
    }
    return value;
}
