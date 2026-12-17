import { PDF_PAGE_OPS_WASM_PATH } from '@app/platform/browser/pdfPageEngine';
import { BrowserLogger } from '@app/utils/browserLogger';

let prefetch: AbortController | null = null;

/** Fetch the page engine once the workspace is interactive. */
export function warmBrowserPdfOpenEngines() {
    if (prefetch) {
        return;
    }
    prefetch = new AbortController();
    const path = PDF_PAGE_OPS_WASM_PATH;
    void fetch(path, { priority: 'low', signal: prefetch.signal })
        .then((response) => response.body?.pipeTo(new WritableStream()))
        .catch((error: unknown) => {
            if (!prefetch?.signal.aborted) {
                BrowserLogger.warn('browser-platform', 'An engine could not be fetched ahead of an open', { path, error });
            }
        });
}

/** An engine's worker downloads its module itself, so a download started for it ahead of time ends, or never starts. */
export function stopPrefetchingBrowserPdfOpenEngines() {
    prefetch ??= new AbortController();
    prefetch.abort();
}
