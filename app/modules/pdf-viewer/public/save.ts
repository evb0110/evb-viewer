export type {
    INativePdfMutationProjection,
    IPdfViewerSaveTransactionDocumentStructure,
    IPdfViewerSaveTransactionNativeCapabilities,
    IPdfViewerNativeMaterializationRequest,
    IPdfViewerSaveTransactionDescriptors,
    IPdfViewerSaveTransactionResult,
} from '@app/modules/pdf-viewer/runtime/save/pdfViewerSaveTransaction.types';
export { NativePdfSaveRequiredError } from '@app/modules/pdf-viewer/runtime/save/nativePdfSaveRequiredError';
export { committedAffectedPageIndices } from '@app/modules/pdf-viewer/runtime/save/nativeMutationProjection';
