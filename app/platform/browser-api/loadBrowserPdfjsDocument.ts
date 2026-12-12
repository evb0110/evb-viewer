import type {TBrowserPdfRevision} from '@app/platform/browser-api/browserPdfRevision';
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
    /** Notified with each delivered range chunk's byte length. */
    onRangeBytesLoaded?: (byteLength: number) => void;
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
export async function loadBrowserPdfjsDocument(
    stored: string | Blob | TBrowserPdfRevision,
    options?: ILoadBrowserPdfjsDocumentOptions,
): Promise<IPdfDocument> {
    const signal = options?.signal;
    if (signal?.aborted) {
        throw getAbortError(signal);
    }
    const {createPdfjsDocumentInitFromBrowserDocument, getPdfjsLib} = await import('@app/platform/browser-api/browserPdfjsDocumentInit');
    if (signal?.aborted) {
        throw getAbortError(signal);
    }
    const pdfjsLib = await getPdfjsLib();
    if (signal?.aborted) {
        throw getAbortError(signal);
    }
    let rejectRangeReadFailure: ((error: Error) => void) | null = null;
    let rejectAbort: ((error: Error) => void) | null = null;
    let loadingTask: ReturnType<typeof pdfjsLib.getDocument> | null = null;
    let destroyPromise: Promise<void> | null = null;
    let destroyTask: (() => Promise<void>) | null = null;
    const rangeReadFailure = new Promise<never>((_resolve, reject) => {
        rejectRangeReadFailure = reject;
    });
    const abortPromise = new Promise<never>((_resolve, reject) => {
        rejectAbort = reject;
    });
    // Prevent unhandled rejections if abort or range failure settles after the race finishes.
    void rangeReadFailure.catch(() => {});
    void abortPromise.catch(() => {});
    const onAbort = () => {
        if (signal) {
            rejectAbort?.(getAbortError(signal));
        }
        void destroyTask?.().catch(() => {});
    };
    signal?.addEventListener('abort', onAbort, {once: true});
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
        ...(options?.onRangeBytesLoaded === undefined ? {} : {onRangeBytesLoaded: options.onRangeBytesLoaded}),
        ...(options?.stopAtErrors === undefined ? {} : {stopAtErrors: options.stopAtErrors}),
    });
    if (signal?.aborted) {
        signal.removeEventListener('abort', onAbort);
        throw getAbortError(signal);
    }
    const task = (loadingTask = pdfjsLib.getDocument(init));
    destroyTask = () => (destroyPromise ??= loadingTask.destroy());
    try {
        return await Promise.race([task.promise, rangeReadFailure, abortPromise]);
    } catch (error) {
        try {
            await destroyTask();
        } catch {
            // Preserve the original load, range-read, or abort failure.
        }
        throw error;
    } finally {
        signal?.removeEventListener('abort', onAbort);
        rejectRangeReadFailure = null;
        rejectAbort = null;
    }
}
