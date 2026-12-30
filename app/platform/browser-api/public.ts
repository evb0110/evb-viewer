import type { prepareBrowserPdfForPrint } from '@app/platform/browser-api/browserPrintLayout';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
export { isSupportedBrowserOpenFileName } from '@app/platform/browser-api/browserFileName';
export { storeHostLaunch } from '@app/platform/browser-api/storeHostLaunch';
export { getBrowserHostPrinter } from '@app/platform/browser/externalDocuments';
export { matchBrowserSearchPageWindowInWorker } from '@app/platform/browser-api/matchBrowserSearchPageWindow';
export { createDjvuPagePreviewSourceFromPath } from '@app/platform/browser-api/createDjvuWorkerFromPath';
export type { TPreparedBrowserPrintPdf } from '@app/platform/browser-api/browserPrintLayout';

export async function preparePdfForBrowserPrint(...args: Parameters<typeof prepareBrowserPdfForPrint>) {
    const printLayout = await import('@app/platform/browser-api/browserPrintLayout');
    return printLayout.prepareBrowserPdfForPrint(...args);
}

export async function openBrowserPrintableRevision(ref: string, expectedToken?: TDocumentRevisionToken | null) {
    const { openBrowserPdfRevision } = await import('@app/platform/browser-api/browserPdfRevision');
    const revision = await openBrowserPdfRevision(ref, expectedToken ?? undefined);
    return { blob: revision.getBlob(), assertCurrent: revision.assertCurrent };
}

export { loadBrowserPdfDocument } from './loadBrowserPdfDocument';
