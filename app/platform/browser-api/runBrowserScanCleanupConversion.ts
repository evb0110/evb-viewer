import type { IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IBrowserScanCleanupSource } from './browserScanCleanupJob';
import { runBrowserEngine } from './runBrowserEngine';

// Direct Blob input for the range-reader integration fixture. The workspace
// acquires its revision through the document store instead.
export async function runBrowserScanCleanupConversion({
    source,
    request,
    signal,
}: {
    source: IBrowserScanCleanupSource;
    request: { sourcePdfPath: string; outputPdfPath: string; options: IScanCleanupOptions };
    signal: AbortSignal;
    readSource: () => Promise<Blob>;
    onProgress: () => void;
}) {
    if (!source.source) {
        throw new Error('Missing PDF');
    }
    const { output } = await runBrowserEngine({ kind: 'scan-convert', options: { settings: request.options } }, [source.source], {
        signal,
    });
    if (!output) {
        throw new Error('Missing output PDF');
    }
    return { pdf: output, release: async () => {} };
}
