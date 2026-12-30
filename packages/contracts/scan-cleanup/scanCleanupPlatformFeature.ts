import type { TDocumentRef } from '@contracts/documentRef';
import type {
    IScanCleanupDetectionRequest,
    IScanCleanupJobClosure,
    IScanCleanupOwnerContext,
    IScanCleanupPlacementAnchorCalibration,
    IScanCleanupPlacementAnchorCalibrationRequest,
    IScanCleanupPreviewCancelRequest,
    IScanCleanupPreviewRequest,
    IScanCleanupRawPreviewEvent,
    IScanCleanupStartRequest,
    TScanCleanupDetectionJobState,
    TScanCleanupDetectionStartResult,
    TScanCleanupJobState,
    TScanCleanupPreviewWireResult,
    TScanCleanupStartResult,
} from '@contracts/scan-cleanup/ipc';
import type {
    IScanCleanupGlobalPreferences,
    IScanCleanupSettingsReadRequest,
    IScanCleanupSettingsResult,
    IScanCleanupSettingsUpdateRequest,
} from '@contracts/scan-cleanup/scanCleanupSettings';
import type { TJobId, TRequestId } from '@contracts/shared';

/**
 * Which Scan Cleanup operations a platform can run. Controls for an
 * unsupported operation, and the automatic callers behind them, stay off
 * rather than failing.
 */
export interface IScanCleanupSupport {
    preview: boolean;
    detection: boolean;
    calibration: boolean;
    conversion: boolean;
}

export interface IScanCleanupPlatformCapability {
    // Which operations the platform runs, answered without a round trip.
    getSupport: () => IScanCleanupSupport;
    preview: (request: IScanCleanupPreviewRequest) => Promise<TScanCleanupPreviewWireResult>;
    cancelPreview: (request: IScanCleanupPreviewCancelRequest) => Promise<boolean>;
    resolvePlacementAnchorCalibration?: (
        request: IScanCleanupPlacementAnchorCalibrationRequest,
    ) => Promise<IScanCleanupPlacementAnchorCalibration>;
    detectAll: (request: IScanCleanupDetectionRequest) => Promise<TScanCleanupDetectionStartResult>;
    cancelDetection: (jobId: TJobId, owner: IScanCleanupOwnerContext) => Promise<boolean>;
    getDetectionJobState: (jobId: TJobId, owner: IScanCleanupOwnerContext) => Promise<TScanCleanupDetectionJobState | null>;
    subscribeDetectionJob: (jobId: TJobId, owner: IScanCleanupOwnerContext) => Promise<TScanCleanupDetectionJobState | null>;
    start: (request: IScanCleanupStartRequest) => Promise<TScanCleanupStartResult>;
    cancel: (jobId: TJobId, owner: IScanCleanupOwnerContext) => Promise<boolean>;
    getJobState: (jobId: TJobId, owner: IScanCleanupOwnerContext) => Promise<TScanCleanupJobState | null>;
    subscribeJob: (jobId: TJobId, owner: IScanCleanupOwnerContext) => Promise<TScanCleanupJobState | null>;
    reconnectJob: (jobId: TJobId, owner: IScanCleanupOwnerContext) => Promise<TScanCleanupJobState | null>;
    pruneGeneratedOutputs: () => Promise<number>;
    getPendingCompletedOutputs?: () => Promise<TDocumentRef[]>;
    acknowledgeCompletedOutputs?: (paths: TDocumentRef[]) => Promise<void>;
    getSettings?: (request: IScanCleanupSettingsReadRequest) => Promise<IScanCleanupSettingsResult>;
    updateSettings?: (request: IScanCleanupSettingsUpdateRequest) => Promise<IScanCleanupSettingsResult>;
    onPreviewRaw: (callback: (payload: IScanCleanupRawPreviewEvent) => void) => () => void;
    onJobState: (callback: (payload: TScanCleanupJobState | IScanCleanupJobClosure) => void) => () => void;
    onDetectionJobState: (callback: (payload: TScanCleanupDetectionJobState | IScanCleanupJobClosure) => void) => () => void;
    onSettingsChanged: (callback: (payload: { settings: IScanCleanupGlobalPreferences; requestId?: TRequestId }) => void) => () => void;
}

export interface IScanCleanupPreviewCapability {
    preview: (request: IScanCleanupPreviewRequest) => Promise<TScanCleanupPreviewWireResult>;
    cancelPreview: (request: IScanCleanupPreviewCancelRequest) => Promise<boolean>;
    onPreviewRaw: (listener: (event: IScanCleanupRawPreviewEvent) => void) => () => void;
}

export type IScanCleanupCapability = IScanCleanupPlatformCapability & IScanCleanupPreviewCapability;

export const FULL_SCAN_CLEANUP_SUPPORT: IScanCleanupSupport = Object.freeze({
    preview: true,
    detection: true,
    calibration: true,
    conversion: true,
});

const NO_SCAN_CLEANUP_SUPPORT: IScanCleanupSupport = Object.freeze({
    preview: false,
    detection: false,
    calibration: false,
    conversion: false,
});

/** What a capability can run; nothing without one. */
export function resolveScanCleanupSupport(capability: Pick<IScanCleanupPlatformCapability, 'getSupport'> | null): IScanCleanupSupport {
    return capability?.getSupport() ?? NO_SCAN_CLEANUP_SUPPORT;
}
