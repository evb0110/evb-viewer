import { getErrorMessage } from '@app/utils/error';
import type { IScanCleanupScratchShortfall, TScanCleanupErrorCode } from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { TTranslationKey } from '@i18n-app';
import { formatBytes, type IByteSizeFormat } from '@app/utils/formatters';

const SCAN_CLEANUP_ERROR_MESSAGE_KEYS = {
    encrypted: 'scanCleanup.errors.encrypted',
    'needs-password': 'scanCleanup.errors.needsPassword',
    'too-large': 'scanCleanup.errors.tooLarge',
    'corrupt-xref': 'scanCleanup.errors.corruptXref',
    'damaged-image': 'scanCleanup.errors.damagedImage',
    'unsupported-filter': 'scanCleanup.errors.unsupportedFilter',
    'no-pages': 'errors.file.noPages',
    'invalid-request': 'scanCleanup.errors.invalidRequest',
    io: 'scanCleanup.errors.io',
    timeout: 'scanCleanup.errors.timeout',
    panic: 'scanCleanup.errors.panic',
    'native-failure': 'scanCleanup.errors.nativeFailure',
    'tools-unavailable': 'scanCleanup.errors.toolsUnavailable',
    'source-missing': 'scanCleanup.errors.sourceMissing',
    'insufficient-scratch': 'scanCleanup.errors.insufficientScratch',
    canceled: 'scanCleanup.errors.canceled',
    'all-blank': 'scanCleanup.runDisabled.allBlank',
    'detection-results-unavailable': 'scanCleanup.errors.detectionResultsUnavailable',
    internal: 'scanCleanup.errors.internal',
} as const satisfies Record<TScanCleanupErrorCode, TTranslationKey>;

const MAX_SCAN_CLEANUP_TECHNICAL_DETAIL_LENGTH = 240;

function getScanCleanupTechnicalDetail(error: unknown) {
    const detail = typeof error === 'string' ? error : error instanceof Error ? getErrorMessage(error) : '';
    const trimmed = detail.trim();
    if (trimmed.length <= MAX_SCAN_CLEANUP_TECHNICAL_DETAIL_LENGTH) {
        return trimmed;
    }
    return `${trimmed.slice(0, MAX_SCAN_CLEANUP_TECHNICAL_DETAIL_LENGTH - 3)}...`;
}

/**
 * Keeps renderer-owned wording localized while retaining a short raw bridge
 * detail for diagnostics when the existing alert/toast has no separate detail
 * channel.
 */
export function formatScanCleanupErrorMessage(message: string, error: unknown) {
    const detail = getScanCleanupTechnicalDetail(error);
    return detail && detail !== message ? `${message} (${detail})` : message;
}

/**
 * Formats the only detection failure that gives the user an actionable
 * storage remedy. The figures stay typed at the bridge and are localized at
 * the detection session's UI boundary.
 */
export function formatScanCleanupScratchMessage(format: IByteSizeFormat, shortfall: IScanCleanupScratchShortfall | undefined) {
    const { t } = format;
    const headline = t('scanCleanup.errors.insufficientScratch');
    if (shortfall === undefined || shortfall.requiredBytes === null || shortfall.availableBytes === null) {
        return headline;
    }
    return `${headline} ${t('scanCleanup.errors.insufficientScratchSpace', {
        required: formatBytes(shortfall.requiredBytes, format),
        available: formatBytes(shortfall.availableBytes, format),
    })}`;
}

export function formatScanCleanupErrorByCode(
    format: IByteSizeFormat,
    errorCode: TScanCleanupErrorCode,
    technicalDetail: unknown,
    scratchShortfall?: IScanCleanupScratchShortfall,
) {
    if (getScanCleanupTechnicalDetail(technicalDetail).includes('Cannot omit form answers')) {
        return format.t('scanCleanup.errors.omittedAnswers');
    }
    if (errorCode === 'insufficient-scratch') {
        return formatScanCleanupScratchMessage(format, scratchShortfall);
    }
    // Expected refusals have a localized remedy; don't repeat raw bridge text.
    return formatScanCleanupErrorMessage(
        format.t(SCAN_CLEANUP_ERROR_MESSAGE_KEYS[errorCode]),
        errorCode === 'source-missing' || errorCode === 'all-blank' ? '' : technicalDetail,
    );
}
