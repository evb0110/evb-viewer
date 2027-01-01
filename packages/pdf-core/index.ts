export {
    buildPdfSaveRestrictions,
    containsPdfEncryptMarker,
    createDefaultPdfConformanceProfile,
    createPdfConformanceProfile,
    detectPdfaLevelFromPdfText,
    hasPdfEncryptMarkersInPdfText,
    PDF_ENCRYPT_SCAN_REGION_BYTES,
} from '@pdf-core/pdfConformanceHelpers';
export {
    DEFAULT_TIFF_DECODE_LIMITS,
    DEFAULT_TIFF_DECODE_MAX_FRAMES,
    DEFAULT_TIFF_DECODE_MAX_PIXELS,
} from '@pdf-core/iterateDecodedTiffFrames';
export type { IIterateDecodedTiffFramesOptions } from '@pdf-core/iterateDecodedTiffFrames';
export { getPdfPageViewBox } from '@pdf-core/pdfTextGeometry';
export type { IPdfPageViewBox } from '@pdf-core/pdfTextGeometry';
export { collectSearchMatchWords } from '@pdf-core/collectSearchMatchWords';
export type {
    INormalizedPdfSearchRequest,
    INormalizedPdfSearchWarmIndexRequest,
    IPdfSearchExcerpt,
    IPdfSearchUtf16Range,
    IResolvedSearchMatchOptions,
    ISearchMatchOptions,
    TPdfSearchUtf16Offset,
} from '@pdf-core/pdfSearchCore';
export {
    buildPdfSearchExcerpt,
    buildOcrTextLayerIndexText,
    assembleSearchablePageText,
    assembleSearchablePageTextItems,
    collapseRepeatedPdfSearchPageText,
    findPdfSearchMatches,
    mapAssembledSearchablePageTextRange,
    normalizeSearchablePageText,
    normalizeSearchText,
    normalizeOptionalSearchPageCount,
    normalizeOptionalSearchRequestId,
    normalizePdfSearchRequestPayload,
    normalizePdfSearchWarmIndexPayload,
    PDF_SEARCH_PROGRESS_RESULT_BATCH_LIMIT,
    SearchRegexError,
    SEARCH_DOCUMENT_REVISION_TOKEN_MAX_LENGTH,
    SEARCH_REGEX_MAX_EXECUTION_MS,
    SEARCH_PDF_PATH_MAX_LENGTH,
    SEARCH_REQUEST_ID_MAX_LENGTH,
} from '@pdf-core/pdfSearchCore';
export {
    buildPageMoveOrder,
    createAllPageSelection,
    createComplementOfPageSelection,
    createComplementPageSelection,
    createEmptyPageSelection,
    createExceptionPageSelection,
    createExplicitPageSelection,
    createMappedPageSelection,
    createPageMoveRange,
    createPageMoveRanges,
    createPredicatePageSelection,
    createRangePageSelection,
    invertPageSelection,
    isPageMoveNoOp,
    isPageMoveOperationNoOp,
    isPageMoveRangesNoOp,
    isPageSelected,
    iteratePageSelection,
    iteratePageSelectionBatches,
    iteratePageSelectionRanges,
    mapPageNumberAfterPageMove,
    mapPageNumberBeforePageMove,
    materializePageSelection,
    pageMoveRangeLength,
    pageMoveRangesRestInsertIndex,
    pageMoveRangesSelectedPageCount,
    pageMoveRestInsertIndex,
    pageSelectionCount,
    togglePageSelection,
} from '@pdf-core/pdfPageSelection';
export type {
    IAllPageSelection,
    IComplementPageSelection,
    IEmptyPageSelection,
    IExceptionPageSelection,
    IExplicitPageSelection,
    IPageMoveRange,
    IPageMoveRangeSegment,
    IPageMoveRanges,
    IMappedPageSelection,
    IPredicatePageSelection,
    IRangePageSelection,
    IPageSelectionBatchOptions,
    TPageIndex,
    TPageMoveOperation,
    TPageNumber,
    TPageSelection,
    TPageSelectionPredicate,
} from '@pdf-core/pdfPageSelection';
export {
    PAGE_LABEL_MAX_WINDOW_PAGES,
    applyPageLabelRange,
    applySparsePageLabelUpdates,
    buildPageLabelSegments,
    buildPageLabelsFromRanges,
    buildWholeDocumentPageLabelRanges,
    countPageLabelDifferences,
    createPageLabelModel,
    derivePageLabelRangesFromLabels,
    findPageByPageLabelInput,
    findPageLabelSegment,
    getPageLabelAt,
    getPageLabelWindow,
    isImplicitDefaultPageLabels,
    normalizePageLabelRanges,
    readPageLabelWindow,
    replacePageLabelRange,
    replacePageLabelRanges,
    setPageLabelAt,
} from '@pdf-core/pdfPageLabels';
export type {
    IDocumentPageLabelEdit,
    IDocumentPageLabelModel,
    IDocumentPageLabelRange,
    IDocumentPageLabelSegment,
    IDocumentPageLabelUpdate,
    IDocumentPageLabelWindow,
    IDocumentPageRange,
    TDocumentPageLabelLookup,
    TDocumentPageLabelStyle,
} from '@pdf-core/pdfPageLabels';
export { PDF_NATIVE_DATE_PATTERN } from '@contracts/pdfDateString';
export {
    countBookmarkItems,
    collectExpectedNativeIdentityIds,
    getTextBoxes,
    normalizePdfNativeAnnotationIdentityBindings,
    PDF_NATIVE_MUTATION_ENUM_VALUES,
    PDF_NATIVE_MUTATION_LIMITS,
    normalizePdfNativeModifiedAt,
    normalizePdfNativeMutationSet,
    shapePointCount,
    splitPdfNativeMutationSetIntoBoundedChunks,
} from '@pdf-core/nativePdfMutationPolicy';
export type {
    IPdfNativePlacedImageNativeToolPayload,
    IPdfNativeValidationOptions,
    TPdfNativeMutationSetNativeToolPayload,
} from '@contracts/nativePdfMutations';
export {
    buildTiffImageIfd,
    measureClassicIfdBytes,
    readTiffResolutionDpi,
    rewriteTiffResolutionDpi,
    writeClassicUncompressedIfds,
} from '@pdf-core/tiffEncoding';
export type { ITiffImageDescriptor, TClassicTiffIfd } from '@pdf-core/tiffEncoding';
export { addJpegJfifDensity, readJpegJfifDensity } from '@pdf-core/addJpegJfifDensity';
export {
    normalizePdfPageRotation,
    normalizePdfUserUnit,
    resolvePdfPhysicalPageSize,
    resolvePdfRasterDimensions,
    scalePdfDpiForPoppler,
    scalePdfSourceDpiForUserUnit,
} from '@pdf-core/popplerPageGeometry';
export type {
    IPdfPageBoxGeometry,
    IPdfPhysicalPageSize,
    IPdfRasterDimensions,
    TPdfPageQuarterRotation,
} from '@pdf-core/popplerPageGeometry';
export { normalizePrintPageNumbers, shouldPrintPageMetricsDirectly } from '@pdf-core/printPageSelection';
