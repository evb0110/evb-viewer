import type {IPdfDocument} from '@app/types/pdfDocument';
import {createAbortError} from '@contracts/isAbortError';

export interface ILoadBrowserPdfjsDocumentOptions {
    stopAtErrors?: boolean;
    signal?: AbortSignal;
    /**
     * Notified synchronously if a backing content-range read fails (including
     * after open, e.g. on revision drift) before the loading task is destroyed.
     */
    onRangeReadFailure?: (error: Error) => void;
}

function getAbortError(signal: AbortSignal): Error {
    return signal.reason instanceof Error ? signal.reason : createAbortError();
}

/**
 * Opens a stored browser document, by path or as one revision's Blob, with PDF.js. The runtime of the current
 * realm is prepared first, so no caller can load without it. A failed load,
 * abort, or range read destroys the loading task here; after a successful load
 * the caller disposes the document through `document.loadingTask.destroy()`.
 */
export async function loadBrowserPdfjsDocument(stored: string | Blob, options?: ILoadBrowserPdfjsDocumentOptions): Promise<IPdfDocument> {
    const signal = options?.signal;
    if (signal?.aborted) {
        throw getAbortError(signal);
    }
    const {createPdfjsDocumentInitFromBrowserDocument, getPdfjsLib} = await import('@app/platform/browser-api/browserPdfjsDocumentInit');
    const pdfjsLib = await getPdfjsLib();
    if (signal?.aborted) {
        throw getAbortError(signal);
    }
    let rejectRangeReadFailure: ((error: Error) => void) | null = null;
    let loadingTask: ReturnType<typeof pdfjsLib.getDocument> | null = null;
    let destroyPromise: Promise<void> | null = null;
    let destroyTask: (() => Promise<void>) | null = null;
    const rangeReadFailure = new Promise<never>((_resolve, reject) => {
        rejectRangeReadFailure = reject;
    });
    const init = await createPdfjsDocumentInitFromBrowserDocument(pdfjsLib, stored, {
        onRangeReadFailure: (error) => {
            const reject = rejectRangeReadFailure;
            reject?.(error);
            try {
                options?.onRangeReadFailure?.(error);
            } finally {
                void destroyTask?.().catch(() => {});
            }
        },
        ...(options?.stopAtErrors === undefined ? {} : {stopAtErrors: options.stopAtErrors}),
    });
    if (signal?.aborted) {
        throw getAbortError(signal);
    }
    const task = (loadingTask = pdfjsLib.getDocument(init));
    destroyTask = () => (destroyPromise ??= loadingTask.destroy());
    let onAbort: (() => void) | null = null;
    const racers: Array<Promise<IPdfDocument>> = [task.promise, rangeReadFailure];
    if (signal) {
        racers.push(
            new Promise<never>((_resolve, reject) => {
                onAbort = () => {
                    reject(getAbortError(signal));
                    void destroyTask?.().catch(() => {});
                };
                if (signal.aborted) {
                    onAbort();
                } else {
                    signal.addEventListener('abort', onAbort, {once: true});
                }
            }),
        );
    }
    try {
        return await Promise.race(racers);
    } catch (error) {
        try {
            await destroyTask();
        } catch {
            // Preserve the original load, abort, or range-read failure.
        }
        throw error;
    } finally {
        if (signal && onAbort) {
            signal.removeEventListener('abort', onAbort);
        }
        rejectRangeReadFailure = null;
    }
}
