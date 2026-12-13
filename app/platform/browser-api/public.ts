import type { preparePdfPrintAppearances } from '@app/platform/browser-api/browserPageOpsCore';
import type { prepareBrowserPdfForPrint } from '@app/platform/browser-api/browserPrintLayout';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
export { isSupportedBrowserOpenFileName } from '@app/platform/browser-api/browserFileName';
export { storeHostLaunch } from '@app/platform/browser-api/storeHostLaunch';
export { getBrowserHostPrinter } from '@app/platform/browser/externalDocuments';
export { isBrowserFullReadTooLargeError } from '@app/platform/browser/browserDocumentReadError';
export { isBrowserQpdfEngineUnavailableError } from '@app/utils/browserOpenErrors';
export { isBrowserWorkerResetError } from '@app/platform/browser-api/browserWorkerClientLifecycle';
export { browserAgentCapability } from '@app/platform/browser-api/browserAgentCapability';
export { browserDjvuCapability } from '@app/platform/browser-api/browserDjvuCapability';
export { browserHostCapability } from '@app/platform/browser-api/browserHostCapability';
export { browserOcrCapability } from '@app/platform/browser-api/browserOcrCapability';
export { canUseBrowserOcr } from '@app/utils/browserOcrSupport';
export { browserScanCleanupCapability } from '@app/platform/browser-api/browserScanCleanupCapability';
export {
    createDesktopScanCleanupRendererPreview,
    registerDesktopScanCleanupPdfPageBorrow,
    type IScanCleanupBorrowedPdfPage,
    type IScanCleanupPdfPageBorrow,
} from '@app/platform/browser-api/createDesktopScanCleanupPageInput';
export type { IScanCleanupRendererPreviewOwner } from '@app/platform/browser-api/createScanCleanupRendererPreview';
export { browserSettingsCapability } from '@app/platform/browser-api/browserSettingsCapability';
export { createBrowserDocumentsCapability } from '@app/platform/browser-api/createBrowserDocumentsCapability';
export { isBrowserFilePickerSetupDeniedError } from '@app/utils/browserOpenErrors';
export { matchBrowserSearchPageWindowInWorker } from '@app/platform/browser-api/matchBrowserSearchPageWindow';
export { createBrowserSearchCapability } from '@app/platform/browser-api/createBrowserSearchCapability';
export { createDjvuPagePreviewSourceFromPath } from '@app/platform/browser-api/createDjvuWorkerFromPath';
export {
    ASSISTANT_IMAGE_RESOURCE_LIMITS,
    createStaticBrowserImagePreview,
    PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS,
    probeBrowserImageFile,
    readBlobAsDataUrl,
} from '@app/platform/browser-api/browserImageResourcePolicy';
export type { IProbedBrowserImage } from '@app/platform/browser-api/browserImageResourcePolicy';
export { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
export {
    createBrowserPdfBoxRaster,
    streamBrowserPdfRasterTiles,
    type IBrowserPdfBoxRaster,
    type IBrowserPdfRasterTileInfo,
    type TStreamBrowserPdfRasterTilesOptions,
} from '@app/platform/browser-api/browserPdfRaster';
export type { TPreparedBrowserPrintPdf } from '@app/platform/browser-api/browserPrintLayout';

export async function preparePdfForBrowserPrint(...args: Parameters<typeof prepareBrowserPdfForPrint>) {
    const printLayout = await import('@app/platform/browser-api/browserPrintLayout');
    return printLayout.prepareBrowserPdfForPrint(...args);
}

export async function prepareBrowserPdfPrintAppearances(...args: Parameters<typeof preparePdfPrintAppearances>) {
    const core = await import('@app/platform/browser-api/browserPageOpsCore');
    return core.preparePdfPrintAppearances(...args);
}

export async function openBrowserPrintableRevision(ref: string, expectedToken?: TDocumentRevisionToken | null) {
    const { openBrowserPdfRevision } = await import('@app/platform/browser-api/browserPdfRevision');
    const revision = await openBrowserPdfRevision(ref, expectedToken ?? undefined);
    return { blob: revision.getBlob(), assertCurrent: revision.assertCurrent };
}

export { loadBrowserPdfDocument } from './loadBrowserPdfDocument';
export { openRangePdfDocument } from './openRangePdfDocument';
