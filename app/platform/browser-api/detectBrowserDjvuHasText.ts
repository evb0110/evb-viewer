import { isAbortError } from '@contracts/isAbortError';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDjvuWorker } from '@app/platform/browser-api/browserDjvuWorkerClient';
import { getBrowserDjvuWorkerSource } from '@app/platform/browser-api/createDjvuWorkerFromPath';
import { throwIfDjvuCanceled } from '@app/platform/browser-api/browserDjvuRasterizer';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';

const DJVU_TEXT_SCAN_YIELD_PAGES = 16;
const DJVU_TEXT_SCAN_CACHE_ENTRIES = 16;

const textScanResults = new Map<string, boolean>();

/**
 * Whether any of the given pages carries a text layer. Pages are read in order
 * until one has text, as the desktop scan does, so a document whose only text
 * is on an unsampled page is still reported correctly. The answer is kept per
 * page set of the file version the worker opened; a worker with no recorded
 * version is scanned every time.
 *
 * A page whose text layer cannot be read does not end the scan, since a later
 * page can still prove text. When no page proves text and some page could not
 * be read, the answer is unknown, so the scan rejects with the first failure
 * instead of reporting no text.
 */
async function scanBrowserDjvuPagesForText(
    djvuPath: TDocumentRef,
    worker: IDjvuWorker,
    pageNumbers: readonly number[],
    pageCount: number,
    signal?: AbortSignal,
) {
    const source = getBrowserDjvuWorkerSource(worker);
    const pageKey = pageNumbers.length === pageCount ? 'all' : pageNumbers.join(',');
    const versionKey = source ? `${djvuPath}\u0000${source.size}\u0000${source.modifiedAt}\u0000${pageKey}` : null;
    const cached = versionKey === null ? undefined : textScanResults.get(versionKey);
    if (cached !== undefined) {
        return cached;
    }
    let hasText = false;
    let readFailure: { error: unknown } | undefined;
    for (let index = 0; index < pageNumbers.length && !hasText; index += 1) {
        throwIfDjvuCanceled(signal);
        try {
            hasText = await worker.pageHasText(pageNumbers[index]!);
        } catch (error) {
            throwIfDjvuCanceled(signal);
            // A terminated worker answers no later page; report why it stopped.
            if (isAbortError(error)) {
                throw readFailure?.error ?? error;
            }
            readFailure ??= { error };
        }
        if ((index + 1) % DJVU_TEXT_SCAN_YIELD_PAGES === 0) {
            await yieldToBrowser();
        }
    }
    if (!hasText && readFailure !== undefined) {
        throw readFailure.error;
    }
    if (versionKey !== null) {
        textScanResults.set(versionKey, hasText);
        for (const key of textScanResults.keys()) {
            if (textScanResults.size <= DJVU_TEXT_SCAN_CACHE_ENTRIES) {
                break;
            }
            textScanResults.delete(key);
        }
    }
    return hasText;
}

/**
 * Whether the document carries a text layer, for document info. A text layer
 * that cannot be read counts as none, as desktop document info reports.
 */
export function detectBrowserDjvuHasText(djvuPath: TDocumentRef, worker: IDjvuWorker, pageCount: number) {
    const pageNumbers = Array.from({ length: pageCount }, (_, index) => index + 1);
    return scanBrowserDjvuPagesForText(djvuPath, worker, pageNumbers, pageCount).catch(() => false);
}

/**
 * Whether an export of these pages leaves source text out and so shows the
 * source-text notice. The output holds only page images either way, so a scan
 * that cannot rule text out keeps the notice rather than dropping it; a
 * canceled export stays canceled.
 */
export function browserDjvuPagesMayHaveText(
    djvuPath: TDocumentRef,
    worker: IDjvuWorker,
    pageNumbers: readonly number[],
    pageCount: number,
    signal?: AbortSignal,
) {
    return scanBrowserDjvuPagesForText(djvuPath, worker, pageNumbers, pageCount, signal).catch((error: unknown) => {
        throwIfDjvuCanceled(signal);
        if (isAbortError(error)) {
            throw error;
        }
        BrowserLogger.warn('djvu-browser', 'Source text notice probe failed', { error: getErrorMessage(error) });
        return true;
    });
}
