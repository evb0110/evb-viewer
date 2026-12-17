export { assertNonEmptyPdfOutput, getPdfPageCount } from '@electron/features/page-ops/main/pdfStructure';
export { extractPages } from '@electron/features/page-ops/main/pageStructure';
export { readNativePdfCatalogPart, readNativePdfOpeningPageIndex } from '@electron/features/page-ops/main/readNativePdfCatalog';
export { isPdfPageOpsCapabilityError, PdfPageOpsCapabilityError } from '@contracts/pageOpsErrors';
export type { TPdfPageOpsCapabilityErrorCode } from '@contracts/pageOpsErrors';
export { pageOpsMainBindings } from '@electron/features/page-ops/main/pageOpsMainBindings';
export { applyPageMetadataRemap } from '@electron/features/page-ops/main/pageMetadataRemap';
