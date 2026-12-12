import { PLATFORM_FEATURE_TRANSPORTS } from '@contracts/platformFeatureTransport';

/** Channels outside the platform-feature specs: file-open grants and the streamed PDF save. */
export const DOCUMENTS_CHANNELS = {
    registerRendererFileOpenToken: 'dialog:registerRendererFileOpenToken',
    registerRendererFileOpenTokens: 'dialog:registerRendererFileOpenTokens',
    allowRendererFileOpen: 'dialog:allowRendererFileOpen',
    allowRendererFileOpenBatch: 'dialog:allowRendererFileOpenBatch',
    fileSavePdfDataBegin: 'file:savePdfData:begin',
    fileSavePdfDataPort: 'file:savePdfData:port',
    fileCommitStagedSerializedPdf: 'file:commitStagedSerializedPdf',
    fileCancelStagedSerializedPdf: 'file:cancelStagedSerializedPdf',
} as const;

export const DOCUMENTS_EVENT_CHANNELS = {
    documentRevisionChanged: PLATFORM_FEATURE_TRANSPORTS.documentFiles.members.onDocumentRevisionChanged.event,
    nativePrintDialogOpened: PLATFORM_FEATURE_TRANSPORTS.documentPdf.members.onNativePrintDialogOpened.event,
    printLayoutReport: PLATFORM_FEATURE_TRANSPORTS.documentPdf.members.onPrintLayoutReport.event,
} as const;
