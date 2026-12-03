import type {IPdfDocument} from '@app/types/pdfDocument';

/**
 * Opens a stored browser document, by path or as one revision's Blob, with PDF.js. The runtime of the current
 * realm is prepared first, so no caller can load without it. A failed load
 * or range read destroys the loading task here; after a successful load the
 * caller disposes the document through `document.loadingTask.destroy()`.
 */
export async function loadBrowserPdfjsDocument(stored: string | Blob, options?: {signal?: AbortSignal}): Promise<IPdfDocument> {
    const signal = options?.signal;
    const abortError = () => (signal?.reason instanceof Error ? signal.reason : new DOMException('Operation was canceled', 'AbortError'));
    if (signal?.aborted) {
        throw abortError();
    }
    const {createPdfjsDocumentInitFromBrowserDocument, getPdfjsLib} = await import('@app/platform/browser-api/browserPdfjsDocumentInit');
    if (signal?.aborted) {
        throw abortError();
    }
    const pdfjsLib = await getPdfjsLib();
    if (signal?.aborted) {
        throw abortError();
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
        const reject = rejectAbort;
        reject?.(abortError());
        void destroyTask?.().catch(() => {});
    };
    signal?.addEventListener('abort', onAbort, {once: true});
    const init = await createPdfjsDocumentInitFromBrowserDocument(pdfjsLib, stored, {
        onRangeReadFailure: (error) => {
            const reject = rejectRangeReadFailure;
            reject?.(error);
            void destroyTask?.().catch(() => {});
        },
    });
    if (signal?.aborted) {
        signal.removeEventListener('abort', onAbort);
        throw abortError();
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
