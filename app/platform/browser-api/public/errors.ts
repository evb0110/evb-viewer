// Error predicates for callers that must not load the browser platform barrel.
export { isBrowserFullReadTooLargeError } from '@app/platform/browser/browserDocumentReadError';
export { isBrowserFilePickerSetupDeniedError, isBrowserQpdfEngineUnavailableError } from '@app/utils/browserOpenErrors';
export { isBrowserWorkerResetError } from '@app/platform/browser-api/browserWorkerClientLifecycle';
