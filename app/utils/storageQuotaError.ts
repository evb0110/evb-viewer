/**
 * Whether a browser storage write failed because this site's storage is full:
 * `QuotaExceededError`, its legacy code 22, or Firefox's older
 * `NS_ERROR_DOM_QUOTA_REACHED`.
 */
export function isStorageQuotaError(error: unknown) {
    return (
        (error instanceof Error || error instanceof DOMException) &&
        (error.name === 'QuotaExceededError' ||
            error.name === 'NS_ERROR_DOM_QUOTA_REACHED' ||
            (error instanceof DOMException && error.code === DOMException.QUOTA_EXCEEDED_ERR))
    );
}
