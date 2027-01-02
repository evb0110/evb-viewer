import { isRecord } from '@contracts/runtimeGuards';

/**
 * Whether a browser storage write failed because this site's storage is full:
 * `QuotaExceededError`, its legacy code 22, or Firefox's older
 * `NS_ERROR_DOM_QUOTA_REACHED`.
 */
export function isStorageQuotaError(error: unknown) {
    if (error instanceof DOMException && error.code === DOMException.QUOTA_EXCEEDED_ERR) {
        return true;
    }
    if (!(error instanceof Error || error instanceof DOMException || isRecord(error))) {
        return false;
    }
    return error.name === 'QuotaExceededError' || error.name === 'NS_ERROR_DOM_QUOTA_REACHED';
}

export function hasStorageQuotaCause(error: unknown): boolean {
    let current: unknown = error;
    for (let depth = 0; depth < 6 && current !== undefined && current !== null; depth += 1) {
        if (isStorageQuotaError(current)) {
            return true;
        }
        current = isRecord(current) && 'cause' in current ? current.cause : undefined;
    }
    return false;
}
