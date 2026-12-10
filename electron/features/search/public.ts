export {pdfSearchDocument, prepareSearchMainBindings, resolveSearchablePdfPath, searchService} from '@electron/features/search/main/ipc';
export {
    ensureSearchIndex,
    getSearchIndexPath,
    searchExistingIndex,
    searchIndexedDocument,
    searchPdfPages,
    type ISearchIndexedDocument,
} from '@electron/features/search/searchIndex';
export {
    extractPdfjsAppendedPageTextBoxes,
    probePdfjsOcrPageBatches,
    readPdfPageTexts,
    streamPdfPageTexts,
} from '@electron/features/search/pdfPageTexts';
export type {IPdfjsOcrProbeBatch} from '@electron/features/search/pdfjsPageTexts';
export {streamItems} from '@electron/features/search/streamItems';
export type {IPageText} from '@electron/features/search/pageText';
