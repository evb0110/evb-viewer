export { assertNonEmptyPdfOutput, getPdfPageCount } from '@electron/features/page-ops/main/pdfStructure';
export { extractPages } from '@electron/features/page-ops/main/pageStructure';
export { resolveNativePageOpsPath } from '@electron/features/page-ops/main/resolveNativePageOpsPath';
export { isPdfPageOpsCapabilityError, PdfPageOpsCapabilityError } from '@contracts/pageOpsErrors';
export type { TPdfPageOpsCapabilityErrorCode } from '@contracts/pageOpsErrors';
export { pageOpsMainBindings } from '@electron/features/page-ops/main/pageOpsMainBindings';
export { applyPageMetadataRemap } from '@electron/features/page-ops/main/pageMetadataRemap';
