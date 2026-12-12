import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {PDF_PAGE_OPS_WASM_PATH} from '@app/platform/browser/pdfPageEngine';
import {BrowserLogger} from '@app/utils/browserLogger';

let prefetch: AbortController | null = null;

/**
 * Downloads the engines every PDF open runs before its first page shows, the page engine and tile renderer,
 * into the HTTP cache once the site or extension has started, so an open's workers read them from the cache
 * instead of the network. qpdf is deferred until an operation actually needs it.
 * Viewer chunks stay cold on the web (`warmupDesktopViewerChunks`); these engines are fetched on the owner's request.
 */
export function warmBrowserPdfOpenEngines() {
    if (prefetch) {
        return;
    }
    prefetch = new AbortController();
    for (const path of [PDF_PAGE_OPS_WASM_PATH, browserWasmPath('evb-pdf-tile.wasm')]) {
        void fetch(path, {priority: 'low', signal: prefetch.signal})
            .then((response) => response.body?.pipeTo(new WritableStream()))
            .catch((error: unknown) => {
                if (!prefetch?.signal.aborted) {
                    BrowserLogger.warn('browser-platform', 'An engine could not be fetched ahead of an open', {path, error});
                }
            });
    }
}

/** An engine's worker downloads its module itself, so a download started for it ahead of time ends, or never starts. */
export function stopPrefetchingBrowserPdfOpenEngines() {
    prefetch ??= new AbortController();
    prefetch.abort();
}
