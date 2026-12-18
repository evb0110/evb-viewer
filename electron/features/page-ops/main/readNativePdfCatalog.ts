import { isRecord } from '@contracts/runtimeGuards';
import { runDesktopEngine } from '@electron/engine';

interface INativePdfCatalogReadOptions {
    commandLabel?: string;
    signal?: AbortSignal;
    cancelGroup?: string;
}

async function readCatalog(inputPath: string, options: INativePdfCatalogReadOptions): Promise<Record<string, unknown>> {
    const { report } = await runDesktopEngine({ kind: 'pdf-operation', options: { operation: 'readCatalog' } }, [inputPath], {
        signal: options.signal,
    });
    if (!isRecord(report.data)) {
        throw new Error('Native PDF catalog read returned an invalid response');
    }
    return report.data;
}

/**
 * Reads one part of the catalog a document shows. The outline and the page
 * labels are read on their own, so only this part's own failure fails the read.
 */
export async function readNativePdfCatalogPart(
    inputPath: string,
    part: 'bookmarks' | 'pageLabels',
    options: INativePdfCatalogReadOptions = {},
): Promise<unknown[]> {
    const catalog = await readCatalog(inputPath, options);
    const value = catalog[part];
    if (!Array.isArray(value)) {
        const error = catalog[`${part}Error`];
        throw new Error(typeof error === 'string' ? error : `Native PDF catalog read returned no ${part}`);
    }
    return value as unknown[];
}

export async function readNativePdfOpeningPageIndex(inputPath: string, options: INativePdfCatalogReadOptions = {}): Promise<number | null> {
    const catalog = await readCatalog(inputPath, options);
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
