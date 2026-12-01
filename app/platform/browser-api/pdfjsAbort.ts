import type {IPdfDocument, IPdfPage} from '@app/types/pdfDocument';
import {awaitWithAbort} from '@app/utils/asyncHelpers';

/**
 * A PDF.js page, or the signal's abort. A page that resolves after the abort
 * belongs to nobody, so it is cleaned up here.
 */
export async function getPdfPageWithAbort(pdf: Pick<IPdfDocument, 'getPage'>, pageNumber: number, signal: AbortSignal): Promise<IPdfPage> {
    const pending = pdf.getPage(pageNumber);
    try {
        return await awaitWithAbort(pending, signal);
    } catch (error) {
        if (signal.aborted) {
            void pending.then(
                (late) => late.cleanup(),
                () => undefined,
            );
        }
        throw error;
    }
}
