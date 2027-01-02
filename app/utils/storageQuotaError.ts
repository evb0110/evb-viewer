import { isRecord } from '@contracts/runtimeGuards';

/**
 * Whether a browser storage write failed because this site's storage is full:
 * `QuotaExceededError`, its legacy code 22, or Firefox's older
 * `NS_ERROR_DOM_QUOTA_REACHED`, including wrapped `.cause` chains.
 */
export function isStorageQuotaError(error: unknown): boolean {
    let current: unknown = error;
    for (let depth = 0; depth < 6 && current !== undefined && current !== null; depth += 1) {
        if (current instanceof DOMException && current.code === DOMException.QUOTA_EXCEEDED_ERR) {
            return true;
        }
        if (
            (current instanceof Error || current instanceof DOMException || isRecord(current)) &&
            (current.name === 'QuotaExceededError' || current.name === 'NS_ERROR_DOM_QUOTA_REACHED')
        ) {
            return true;
        }
        current = isRecord(current) && 'cause' in current ? current.cause : undefined;
    }
    return false;
}
