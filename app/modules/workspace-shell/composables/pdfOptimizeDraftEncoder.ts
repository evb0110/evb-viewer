import type { IPdfOptimizeDraftSample } from '@contracts/electronApiDocuments';
import type { TPdfOptimizeDraftOptions } from '@app/types/pdfOptimizeDraft';

export interface IPdfOptimizeDraftEncodeRequest {
    sample?: IPdfOptimizeDraftSample | undefined;
    options: TPdfOptimizeDraftOptions;
}

/** A session's worker keeps the decoded source. The dialog serializes calls to its encoder. */
export function createPdfOptimizeDraftEncoder(sample: IPdfOptimizeDraftSample, signal: AbortSignal) {
    const worker = new Worker(new URL('./pdfOptimizeDraft.worker.ts', import.meta.url), { type: 'module' });
    signal.addEventListener('abort', () => worker.terminate(), { once: true });

    let original: IPdfOptimizeDraftSample | undefined = sample;
    return async (options: TPdfOptimizeDraftOptions) => {
        signal.throwIfAborted();
        const { promise, resolve, reject } = Promise.withResolvers<Uint8Array | null>();
        const abort = () => reject(signal.reason);
        signal.addEventListener('abort', abort, { once: true });
        worker.onmessage = (event: MessageEvent<Uint8Array | null>) => resolve(event.data);
        worker.onerror = (error) => reject(new Error(error.message));
        try {
            worker.postMessage({ sample: original, options } satisfies IPdfOptimizeDraftEncodeRequest);
            original = undefined;
            return await promise;
        } finally {
            signal.removeEventListener('abort', abort);
            worker.onmessage = null;
            worker.onerror = null;
        }
    };
}
