export { isBrowserFullReadTooLargeError } from '@app/platform/browser/browserDocumentReadError';

const BROWSER_FILE_PICKER_SETUP_DENIED_CODE = 'browser-file-picker-setup-denied';

export class BrowserFilePickerSetupDeniedError extends Error {
    public constructor() {
        super(BROWSER_FILE_PICKER_SETUP_DENIED_CODE);
        this.name = 'BrowserFilePickerSetupDeniedError';
    }
}

export function isBrowserFilePickerSetupDeniedError(error: unknown): error is BrowserFilePickerSetupDeniedError {
    return error instanceof BrowserFilePickerSetupDeniedError;
}

/** A worker or module load failure does not judge the document. */
export function isBrowserEngineUnavailableError(error: unknown) {
    if (!(error instanceof Error)) {
        return false;
    }
    const code = Reflect.get(error, 'code');
    return error.name === 'BrowserPageOpsWorkerUnavailableError' || code === 'io' || code === 'native-unavailable';
}
