import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { BrowserLogger } from '@app/utils/browserLogger';

let prefetch: AbortController | null = null;

/** Fetch the document engine once the workspace is interactive. */
export function warmBrowserPdfOpenEngines() {
    if (prefetch) {
        return;
    }
    prefetch = new AbortController();
    // Frozen pages cannot drain the response. A late WASM download alone can
    // exceed Chromium's history cache buffer and force a full reload on Back.
    globalThis.addEventListener?.('pagehide', stopPrefetchingBrowserPdfOpenEngines, { once: true, signal: prefetch.signal });
    const path = browserWasmPath('evb-engine.wasm');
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
