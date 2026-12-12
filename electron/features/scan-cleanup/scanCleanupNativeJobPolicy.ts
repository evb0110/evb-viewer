import type { IScanCleanupErrorEnvelope, TScanCleanupErrorCode } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { isJobBrokerLowMemoryAdmissionError } from '@electron/resources/jobBroker';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { isRecord } from '@contracts/runtimeGuards';
import { SCAN_CLEANUP_ERROR_CODES, SCAN_CLEANUP_SCRATCH_SHORTFALL_SCHEMA } from '@contracts/scan-cleanup/ipc';
import {
    getScanCleanupEngineIdentitySync,
    isScanCleanupEngineError,
    resolveScanCleanupSingleWasmPath,
} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import { ScanCleanupInsufficientScratchError, ScanCleanupNativeToolUnavailableError } from '@evb/scan-cleanup/core/errors';
import { SCAN_CLEANUP_PAGE_SCOPE_ERROR_CODE, ScanCleanupPageScopeError } from '@evb/scan-cleanup/core/pageScope';
import * as v from 'valibot';

export function resolveScanCleanupEnginePath() {
    return getScanCleanupEngineIdentitySync() === null ? null : resolveScanCleanupSingleWasmPath();
}

export function classifyScanCleanupNativeError(error: unknown, aborted: boolean): TScanCleanupErrorCode {
    if (aborted) {
        return 'canceled';
    }
    if (isJobBrokerLowMemoryAdmissionError(error)) {
        return 'timeout';
    }
    if (isScanCleanupEngineError(error)) {
        if (error.nativeErrorCode !== undefined) {
            return error.nativeErrorCode;
        }
        if (error.code === 'ENGINE_UNAVAILABLE') {
            return 'tools-unavailable';
        }
        if (error.code === 'ENGINE_MEMORY_BOUND') {
            return 'too-large';
        }
        if (error.code === 'ENGINE_INVALID_REQUEST') {
            return 'invalid-request';
        }
        return 'native-failure';
    }
    const errorCode = error && typeof error === 'object' && 'code' in error ? (error as { code?: unknown }).code : undefined;
    if (typeof errorCode === 'string' && SCAN_CLEANUP_ERROR_CODES.includes(errorCode as TScanCleanupErrorCode)) {
        return errorCode as TScanCleanupErrorCode;
    }
    if (error instanceof ScanCleanupNativeToolUnavailableError || error instanceof ScanCleanupInsufficientScratchError) {
        return error.code;
    }
    if (error instanceof ScanCleanupPageScopeError || errorCode === SCAN_CLEANUP_PAGE_SCOPE_ERROR_CODE) {
        return 'invalid-request';
    }
    if (hasNativeErrorCode(error)) {
        return error.code;
    }
    if (errorCode === 'ENOENT') {
        return 'tools-unavailable';
    }
    if (errorCode === 'SCAN_CLEANUP_INVALID_PAGE_SCOPE') {
        return 'invalid-request';
    }
    return 'internal';
}

export function scanCleanupScratchShortfall(error: unknown): Pick<IScanCleanupErrorEnvelope, 'details'> {
    if (!isRecord(error)) {
        return {};
    }
    const detailsShortfall = isRecord(error.details) ? error.details.scratchShortfall : undefined;
    const scratchShortfall =
        detailsShortfall ??
        error.scratchShortfall ??
        (error.code === 'insufficient-scratch'
            ? {
                  availableBytes: error.availableBytes,
                  requiredBytes: error.requiredBytes,
              }
            : undefined);
    if (scratchShortfall === undefined) {
        return {};
    }
    const parsed = v.safeParse(SCAN_CLEANUP_SCRATCH_SHORTFALL_SCHEMA, scratchShortfall, { abortEarly: true });
    if (!parsed.success) {
        return {};
    }
    return { details: { scratchShortfall: parsed.output } };
}

export const SCAN_CLEANUP_EVENT_REPLAY_TTL_MS = 60_000;
export const SCAN_CLEANUP_TERMINAL_RECORD_TTL_MS = 60_000;
export const SCAN_CLEANUP_JOB_RETENTION_POLICY = {
    eventReplayTtlMs: SCAN_CLEANUP_EVENT_REPLAY_TTL_MS,
    terminalRecordTtlMs: SCAN_CLEANUP_TERMINAL_RECORD_TTL_MS,
} as const;
