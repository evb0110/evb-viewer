export {
    PDF_ENGINE_ERROR_CODES,
    PdfEngineError,
    PdfRangeJspiUnavailableError,
    UnsupportedPdfPageTextError,
    assertNever,
    awaitWithAbort,
    createAbortError,
    createPdfEngineErrorFromEnvelope,
    getErrorMessage,
    isAbortError,
    type IPdfEngineErrorEnvelope,
    type IPdfEngineErrorOptions,
    type TPdfEngineErrorCode,
} from './errors';

export {
    PDF_ENGINE_ERROR_ENVELOPE_SCHEMA,
    PDF_PAGE_IMAGE_MAX_PIXELS,
    PDF_PAGE_IMAGE_RESULT_SCHEMA,
    PDF_PAGE_TILE_REQUEST_SCHEMA,
    PDF_RASTER_LAYER_POLICIES,
    PDF_VIEWER_ANNOTATIONS_SCHEMA,
    PDF_VIEWER_ANNOTATION_INDEX_SCHEMA,
    PDF_VIEWER_ANNOTATION_INTENT_SCHEMA,
    PDF_VIEWER_ANNOTATION_SCHEMA,
    PDF_VIEWER_DATA_MAX_JSON_BYTES,
    PDF_VIEWER_DATA_SCHEMA,
    PDF_VIEWER_QUERY_SCHEMA,
    PDF_VIEWER_REFERENCE_SCHEMA,
    PDF_VIEWER_SLICE_MAX_BYTES,
    PDF_VIEWER_TEXT_CONTENT_SCHEMA,
    decodePdfEngineErrorEnvelope,
    isMatchingPdfViewerDataResult,
    type IDecodePdfEngineErrorOptions,
    type TPdfPageImageResult,
    type TPdfPageTileRequest,
    type TPdfRasterLayerPolicy,
    type TPdfStructureTree,
    type TPdfViewerAnnotation,
    type TPdfViewerAnnotationIntent,
    type TPdfViewerAnnotations,
    type TPdfViewerData,
    type TPdfViewerQuery,
} from './schemas';

export {
    AnnotationMode,
    type IOpenPdfDocumentBaseOptions,
    type IPdfAnnotation,
    type IPdfDocument,
    type IPdfLoadingTask,
    type IPdfMarkedContent,
    type IPdfNativeAnnotationAppearance,
    type IPdfPage,
    type IPdfPageRenderOptions,
    type IPdfPageViewport,
    type IPdfPageViewportCloneOptions,
    type IPdfPageViewportOptions,
    type IPdfPageViewportRawDims,
    type IPdfRangeSource,
    type IPdfRasterTarget,
    type IPdfRef,
    type IPdfRenderTask,
    type IPdfRenderToRgbaOptions,
    type IPdfRgbaImage,
    type IPdfTextContent,
    type IPdfTextContentChunk,
    type IPdfTextContentOptions,
    type IPdfTextItem,
    type IPdfTextStyle,
    type IPdfViewport,
    type IPdfWorkerLike,
    type TAnnotationMode,
    type TOpenPdfDocumentOptions,
    type TPdfAppearanceEdit,
    type TPdfMatrix,
    type TPdfPageRenderOptions,
    type TPdfTextBox,
    type TWasmBinarySource,
} from './types';

export {
    PDF_READER_WIRE,
    PDF_TILE_WIRE,
    buildCloseViewerSessionFrame,
    buildReaderFileRequestFrame,
    decodePdfViewerSliceResponse,
    encodePdfViewerSliceOptions,
    parseViewerDataJsonFrame,
    toTransferableUint8Array,
    type IReaderFileRequest,
} from './wire';

export { createPdfPageViewport } from './viewport';

export {
    DEFAULT_WASM_MEMORY_HIGH_WATER_BYTES,
    WASM_ENGINE_FAULT,
    WASM_REQUEST_ALLOCATION_ABI_VERSION,
    admitWasmTool,
    callWasmTool,
    callWasmToolJspi,
    callWasmToolJspiWithWriter,
    callWasmToolWithWriter,
    compileWasmBinary,
    exceedsWasmMemoryHighWater,
    fillCheckedWasmCryptoRandom,
    getCheckedWasmMemoryView,
    instantiateWasmTool,
    instantiateWasmToolAsync,
    isWasmRuntimeError,
    readWasmJspiApi,
    requireWasmJspiApi,
    type IWasmCallLimits,
    type IWasmCallOptions,
    type IWasmJspiApi,
    type IWasmToolAbi,
    type IWasmToolExports,
    type TWasmCallResult,
    type TWasmRequestWriter,
} from './wasmTool';

export {
    chooseSubtileGrid,
    openPdfPageTileSession,
    renderPdfPageTile,
    type IPdfPageTileSession,
    type ISubtileGrid,
    type TPdfPageTileRenderRequest,
} from './tileSession';

export { renderPdfPageTiles, renderPdfPageToRgba, type TPdfTileReader } from './renderTiles';

export { createPdfEngineDocument, openPdfEngineDocument, type IPdfEngineDocumentOptions } from './document';

export {
    createAsyncRangeBlockReader,
    createBytesSyncSource,
    createSyncBlobSource,
    createSyncBoundedBlockReader,
    type IAsyncRangeBlockReader,
    type IAsyncRangeBlockReaderOptions,
    type IAsyncRangeBlockReaderStats,
    type ISyncBlobReaderLike,
    type ISyncBoundedBlockBacking,
    type ISyncByteSource,
} from './rangeBlockCache';

export {
    PDF_ENGINE_WORKER_MAIN_TO_WORKER_SCHEMA,
    PDF_ENGINE_WORKER_TO_MAIN_SCHEMA,
    parsePdfEngineWorkerMainToWorkerMessage,
    parsePdfEngineWorkerToMainMessage,
    type TPdfEngineWorkerMainToWorkerMessage,
    type TPdfEngineWorkerToMainMessage,
} from './workerProtocol';

export { createPdfEngineWorkerController, type IPdfEngineWorkerControllerOptions, type TPdfEngineWorkerPostReply } from './rangeWorker';

export {
    allocateViewerSourceId,
    createSyncPdfReaderRunner,
    openDocument,
    openJspiRangePdfDocument,
    openSyncPdfDocument,
    type IJspiRangeHostOptions,
    type ISyncPdfHostOptions,
    type ISyncPdfReaderRunner,
} from './hosts';
