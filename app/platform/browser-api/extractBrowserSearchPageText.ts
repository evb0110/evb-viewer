import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import type { IPdfOcrPageTextVisibility } from '@contracts/pdfOcrTextVisibility';
import type { IOcrWord } from '@contracts/shared';
import { readPdfPageText, type IPdfPageTextEvbLayer, type IPdfPageTextSource, type TPdfPageCropStatus } from '@pdf-core/pdfPageText';

interface IBrowserSearchTextPageLike extends IPdfPageTextSource {
    cleanup?(): void;
}

export interface IExtractBrowserSearchPageTextOptions {
    shouldContinue?: () => Promise<boolean> | boolean;
    signal?: AbortSignal;
    /** Aborts active extraction with the failure signal's original Error (e.g. post-open range failure). */
    failureSignal?: AbortSignal;
    /** Requests positioned text-item word boxes when the caller needs highlight geometry. */
    includeWordBoxes?: boolean;
    visibility?: IPdfOcrPageTextVisibility;
    evbLayer?: IPdfPageTextEvbLayer;
    cropStatus?: TPdfPageCropStatus;
    maxOutputBytes?: number;
}

/*
 * BGX-2: Page text extraction does not expose a cancellable handle inside a
 * single awaited getTextContent() step, so cancellation can overshoot by at
 * most the currently awaited page extraction step.
 */
export interface IBrowserSearchPageData {
    text: string;
    words?: IOcrWord[];
    pageWidth?: number;
    pageHeight?: number;
    /** The CropBox hid some of the page's text, as desktop search leaves out. */
    croppedText?: true;
    /** True when extraction stopped because this page exceeded its UTF-8 byte budget. */
    overBudget?: true;
    textUnavailable?: true;
    incompleteText?: true;
}

function createBrowserSearchCanceledError() {
    return new Error('ERR_BROWSER_SEARCH_CANCELED');
}

function getFailureSignalError(signal: AbortSignal) {
    return signal.reason instanceof Error ? signal.reason : new Error(String(signal.reason ?? 'Browser PDF range read failed'));
}

async function cleanupBrowserSearchPage(page: IBrowserSearchTextPageLike) {
    try {
        await Promise.resolve(page.cleanup?.());
    } catch {
        // Page cleanup is a best-effort memory hint.
    }
}

async function runVisibleSearchRead(
    page: IBrowserSearchTextPageLike,
    includeWordBoxes: boolean,
    includeViewBox: boolean,
    options: IExtractBrowserSearchPageTextOptions,
): Promise<IBrowserSearchPageData> {
    if (options.failureSignal?.aborted) {
        throw getFailureSignalError(options.failureSignal);
    }
    const controller = new AbortController();
    const abortWithFailure = () => {
        const error = getFailureSignalError(options.failureSignal!);
        if (!controller.signal.aborted) {
            controller.abort(error);
        }
        throw error;
    };
    const abortCanceled = () => {
        const error = createBrowserSearchCanceledError();
        if (!controller.signal.aborted) {
            controller.abort(error);
        }
        throw error;
    };
    const checkContinue = async () => {
        if (options.failureSignal?.aborted) {
            abortWithFailure();
        }
        if (options.signal?.aborted || (await options.shouldContinue?.()) === false) {
            abortCanceled();
        }
    };
    const onExternalAbort = () => {
        if (!controller.signal.aborted) {
            controller.abort(createBrowserSearchCanceledError());
        }
    };
    const onFailureAbort = () => {
        if (!controller.signal.aborted && options.failureSignal) {
            controller.abort(getFailureSignalError(options.failureSignal));
        }
    };
    if (options.signal?.aborted) {
        controller.abort(createBrowserSearchCanceledError());
    } else {
        options.signal?.addEventListener('abort', onExternalAbort, { once: true });
    }
    options.failureSignal?.addEventListener('abort', onFailureAbort, { once: true });
    try {
        const adaptedPage: IPdfPageTextSource = {
            ...(includeViewBox && page.view !== undefined ? { view: page.view } : {}),
            ...(typeof page.streamTextContent === 'function'
                ? {
                      streamTextContent: (textOptions) => page.streamTextContent!(textOptions),
                  }
                : {}),
            ...(typeof page.getStructTree === 'function'
                ? {
                      getStructTree: async () => {
                          const structTree = await awaitWithAbort(page.getStructTree!(), controller.signal);
                          await checkContinue();
                          return structTree;
                      },
                  }
                : {}),
            getTextContent: async (textOptions) => {
                const content = await awaitWithAbort(page.getTextContent(textOptions), controller.signal);
                await checkContinue();
                return content;
            },
        };

        const result = await awaitWithAbort(
            readPdfPageText(adaptedPage, {
                purpose: 'visible-search',
                ...(includeWordBoxes ? { includeWordBoxes: true } : {}),
                ...(options.visibility === undefined ? {} : { visibility: options.visibility }),
                ...(options.evbLayer === undefined ? {} : { evbLayer: options.evbLayer }),
                ...(options.cropStatus === undefined ? {} : { cropStatus: options.cropStatus }),
                ...(options.maxOutputBytes === undefined ? {} : { maxOutputBytes: options.maxOutputBytes }),
                signal: controller.signal,
                yieldControl: async () => {
                    await yieldToBrowser();
                    await checkContinue();
                },
            }),
            controller.signal,
        );
        await checkContinue();
        if (result.status === 'unavailable') {
            if (result.reason === 'output-budget-exceeded') {
                return {
                    text: '',
                    overBudget: true,
                };
            }
            if (result.reason === 'unsupported-text') {
                return { text: '', textUnavailable: true };
            }
            throw new Error(result.message);
        }
        return {
            text: result.text,
            ...(result.incompleteText ? { incompleteText: true } : {}),
            ...(result.words === undefined ? {} : { words: result.words }),
            ...(result.pageWidth === undefined ? {} : { pageWidth: result.pageWidth }),
            ...(result.pageHeight === undefined ? {} : { pageHeight: result.pageHeight }),
            ...(result.croppedText === undefined ? {} : { croppedText: result.croppedText }),
        };
    } finally {
        options.signal?.removeEventListener('abort', onExternalAbort);
        options.failureSignal?.removeEventListener('abort', onFailureAbort);
        await cleanupBrowserSearchPage(page);
    }
}

export async function extractBrowserSearchPageText(page: IBrowserSearchTextPageLike, options: IExtractBrowserSearchPageTextOptions = {}) {
    return (await runVisibleSearchRead(page, false, true, options)).text;
}

export async function extractBrowserSearchPageData(
    page: IBrowserSearchTextPageLike,
    options: IExtractBrowserSearchPageTextOptions = {},
): Promise<IBrowserSearchPageData> {
    return runVisibleSearchRead(page, options.includeWordBoxes === true, true, options);
}
