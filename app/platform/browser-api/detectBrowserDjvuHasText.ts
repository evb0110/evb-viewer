import type {TDocumentRef} from '@contracts/documentRef';
import type {IDjvuWorker} from '@app/platform/browser-api/browserDjvuWorkerClient';
import {getBrowserDjvuWorkerSource} from '@app/platform/browser-api/createDjvuWorkerFromPath';
import {throwIfDjvuCanceled} from '@app/platform/browser-api/browserDjvuRasterizer';
import {yieldToBrowser} from '@app/utils/yieldToBrowser';

const DJVU_TEXT_SCAN_YIELD_PAGES = 16;
const DJVU_TEXT_SCAN_CACHE_ENTRIES = 16;

const textScanResults = new Map<string, boolean>();

/**
 * Whether any of the given pages carries a text layer. Pages are read in order
 * until one has text, as the desktop scan does, so a document whose only text
 * is on an unsampled page is still reported correctly. The answer is kept per
 * page set of the file version the worker opened; a worker with no recorded
 * version is scanned every time.
 */
export async function detectBrowserDjvuHasText(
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
    let scanComplete = true;
    for (let index = 0; index < pageNumbers.length && !hasText; index += 1) {
        throwIfDjvuCanceled(signal);
        try {
            hasText = await worker.pageHasText(pageNumbers[index]!);
        } catch {
            scanComplete = false;
        }
        if ((index + 1) % DJVU_TEXT_SCAN_YIELD_PAGES === 0) {
            await yieldToBrowser();
        }
    }
    if (versionKey !== null && (hasText || scanComplete)) {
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
