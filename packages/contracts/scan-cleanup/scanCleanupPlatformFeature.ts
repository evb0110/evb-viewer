import * as v from 'valibot';
import type { TRequestId } from '@contracts/shared';
import { parseDocumentRef } from '@contracts/documentRef';
import {
    SCAN_CLEANUP_DETECTION_ARGS_SCHEMA,
    SCAN_CLEANUP_OWNED_JOB_ARGS_SCHEMA,
    SCAN_CLEANUP_PLACEMENT_ANCHOR_CALIBRATION_ARGS_SCHEMA,
    SCAN_CLEANUP_START_ARGS_SCHEMA,
} from '@contracts/scan-cleanup/ipcRequestCodecs';
import {
    SCAN_CLEANUP_PREVIEW_PAGE_FACTS_ARGS_SCHEMA,
    SCAN_CLEANUP_READ_PREVIEW_SOURCE_PLANE_ARGS_SCHEMA,
    type IScanCleanupPreviewPageFactsRequest,
    type IScanCleanupPreviewPageInputOptions,
    type TScanCleanupPreviewPageFactsResult,
    type TScanCleanupReadPreviewSourcePlaneRequest,
    type TScanCleanupReadPreviewSourcePlaneResult,
} from '@contracts/scan-cleanup/previewPageInput';
import type {
    IScanCleanupPlacementAnchorCalibration,
    IScanCleanupPreviewCancelRequest,
    IScanCleanupPreviewRequest,
    IScanCleanupRawPreviewEvent,
    TScanCleanupDetectionJobState,
    TScanCleanupDetectionStartResult,
    IScanCleanupJobClosure,
    TScanCleanupJobState,
    TScanCleanupPreviewWireResult,
    TScanCleanupStartResult,
} from '@contracts/scan-cleanup/ipc';
import {
    defineForwardedPlatformMethod,
    definePlatformFeature,
    type TFeatureCapability,
    type TFeatureEventMap,
    type TFeatureInvokeMap,
} from '@contracts/platformFeature';
import {
    decodeScanCleanupSettingsReadRequest,
    decodeScanCleanupSettingsUpdateRequest,
    type IScanCleanupGlobalPreferences,
    type IScanCleanupSettingsResult,
} from '@contracts/scan-cleanup/scanCleanupSettings';

const OMITTED_BROWSER_METHOD = {
    unsupported: 'omitted',
    reason: 'requires-native-backend',
} as const;

const booleanResult = v.boolean();
const documentRef = v.pipe(
    v.string(),
    v.check((value) => parseDocumentRef(value) !== null, 'invalid scan-cleanup document reference'),
    v.transform((value) => parseDocumentRef(value)!),
);
const voidResult = v.pipe(
    v.undefined(),
    v.transform(() => {}),
);
const nonNegativeInteger = v.message(
    v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    'invalid scan-cleanup non-negative integer result',
);
// Settings request decoders retain legacy key normalization and file repair semantics.
const settingsReadArgs = v.strictTuple([v.pipe(v.unknown(), v.transform(decodeScanCleanupSettingsReadRequest))]);
const settingsUpdateArgs = v.strictTuple([v.pipe(v.unknown(), v.transform(decodeScanCleanupSettingsUpdateRequest))]);
const previewPageFactsArgs = SCAN_CLEANUP_PREVIEW_PAGE_FACTS_ARGS_SCHEMA;
const readPreviewSourcePlaneArgs = SCAN_CLEANUP_READ_PREVIEW_SOURCE_PLANE_ARGS_SCHEMA;
const detectionArgs = SCAN_CLEANUP_DETECTION_ARGS_SCHEMA;
const startArgs = SCAN_CLEANUP_START_ARGS_SCHEMA;
const placementAnchorCalibrationArgs = SCAN_CLEANUP_PLACEMENT_ANCHOR_CALIBRATION_ARGS_SCHEMA;
const ownedJobArgs = SCAN_CLEANUP_OWNED_JOB_ARGS_SCHEMA;
// Main is the trusted side of the bridge: what it returns or emits is typed, not decoded again.
const trusted = <T>() => v.custom<T>(() => true);
const previewPageFactsResult = trusted<TScanCleanupPreviewPageFactsResult>();
const readPreviewSourcePlaneResult = trusted<TScanCleanupReadPreviewSourcePlaneResult>();
const detectionStartResult = trusted<TScanCleanupDetectionStartResult>();
const startResult = trusted<TScanCleanupStartResult>();
const placementAnchorCalibrationResult = trusted<IScanCleanupPlacementAnchorCalibration>();
const jobState = trusted<TScanCleanupJobState | null>();
const detectionJobState = trusted<TScanCleanupDetectionJobState | null>();
const jobEvent = trusted<TScanCleanupJobState | IScanCleanupJobClosure>();
const detectionEvent = trusted<TScanCleanupDetectionJobState | IScanCleanupJobClosure>();
const settingsFile = trusted<IScanCleanupSettingsResult>();
const settingsChange = trusted<{
    settings: IScanCleanupGlobalPreferences;
    requestId?: TRequestId;
}>();
const method = defineForwardedPlatformMethod;
const supportResult = v.strictObject({
    preview: v.boolean(),
    detection: v.boolean(),
    calibration: v.boolean(),
    conversion: v.boolean(),
});

export const SCAN_CLEANUP_PLATFORM_FEATURE = definePlatformFeature({
    key: 'scanCleanup',
    required: {
        browser: true,
        electron: true,
    },
    methods: {
        // Which operations the platform runs, answered without a round trip.
        getSupport: {
            kind: 'sync',
            args: v.strictTuple([]),
            result: supportResult,
            browser: { method: 'getSupport' },
            lazy: 'direct',
        },
        getPreviewPageFacts: {
            kind: 'async',
            ipc: {
                args: previewPageFactsArgs,
                result: previewPageFactsResult,
            },
            client: {
                mapArgs: (request: IScanCleanupPreviewPageFactsRequest, _options?: IScanCleanupPreviewPageInputOptions) =>
                    [request] as [IScanCleanupPreviewPageFactsRequest],
            },
            main: {
                method: 'getPreviewPageFacts',
                context: 'sender',
            },
            optionalWhenImplemented: true,
            required: {
                browser: false,
                electron: true,
            },
            browser: OMITTED_BROWSER_METHOD,
            lazy: 'forwarded',
        },
        readPreviewSourcePlane: {
            kind: 'async',
            ipc: {
                args: readPreviewSourcePlaneArgs,
                result: readPreviewSourcePlaneResult,
            },
            client: {
                mapArgs: (request: TScanCleanupReadPreviewSourcePlaneRequest, _options?: IScanCleanupPreviewPageInputOptions) =>
                    [request] as [TScanCleanupReadPreviewSourcePlaneRequest],
            },
            main: {
                method: 'readPreviewSourcePlane',
                context: 'sender',
            },
            optionalWhenImplemented: true,
            required: {
                browser: false,
                electron: true,
            },
            browser: OMITTED_BROWSER_METHOD,
            lazy: 'forwarded',
        },
        resolvePlacementAnchorCalibration: method({
            name: 'resolvePlacementAnchorCalibration',
            args: placementAnchorCalibrationArgs,
            result: placementAnchorCalibrationResult,
            main: 'resolvePlacementAnchorCalibration',
            optionalWhenImplemented: true,
        }),
        detectAll: method({
            name: 'detectAll',
            args: detectionArgs,
            result: detectionStartResult,
            main: 'detectAll',
        }),
        cancelDetection: method({
            name: 'cancelDetection',
            args: ownedJobArgs,
            result: booleanResult,
            main: 'cancelDetection',
        }),
        getDetectionJobState: method({
            name: 'getDetectionJobState',
            args: ownedJobArgs,
            result: detectionJobState,
            main: 'getDetectionJobState',
        }),
        subscribeDetectionJob: method({
            name: 'subscribeDetectionJob',
            args: ownedJobArgs,
            result: detectionJobState,
            main: 'subscribeDetectionJob',
        }),
        start: method({
            name: 'start',
            args: startArgs,
            result: startResult,
            main: 'start',
        }),
        cancel: method({
            name: 'cancel',
            args: ownedJobArgs,
            result: booleanResult,
            main: 'cancel',
        }),
        getJobState: method({
            name: 'getJobState',
            args: ownedJobArgs,
            result: jobState,
            main: 'getJobState',
        }),
        subscribeJob: method({
            name: 'subscribeJob',
            args: ownedJobArgs,
            result: jobState,
            main: 'subscribeJob',
        }),
        reconnectJob: method({
            name: 'reconnectJob',
            args: ownedJobArgs,
            result: jobState,
            main: 'reconnectJob',
        }),
        pruneGeneratedOutputs: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([]),
                result: nonNegativeInteger,
            },
            main: {
                method: 'pruneGeneratedOutputs',
                context: 'none',
            },
            browser: { method: 'pruneGeneratedOutputs' },
            lazy: 'forwarded',
        },
        getPendingCompletedOutputs: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([]),
                result: v.array(documentRef),
            },
            main: {
                method: 'getPendingCompletedOutputs',
                context: 'sender',
            },
            browser: { method: 'getPendingCompletedOutputs' },
            optionalWhenImplemented: true,
            lazy: 'forwarded',
        },
        acknowledgeCompletedOutputs: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([v.array(documentRef)]),
                result: voidResult,
            },
            main: {
                method: 'acknowledgeCompletedOutputs',
                context: 'none',
            },
            browser: { method: 'acknowledgeCompletedOutputs' },
            optionalWhenImplemented: true,
            lazy: 'forwarded',
        },
        getSettings: method({
            name: 'getSettings',
            args: settingsReadArgs,
            result: settingsFile,
            main: 'getSettings',
            optionalWhenImplemented: true,
        }),
        updateSettings: method({
            name: 'updateSettings',
            args: settingsUpdateArgs,
            result: settingsFile,
            main: 'updateSettings',
            optionalWhenImplemented: true,
        }),
    },
    events: {
        onJobState: {
            kind: 'event',
            payload: jobEvent,
            browser: { method: 'onJobState' },
            lazy: 'forwarded',
        },
        onDetectionJobState: {
            kind: 'event',
            payload: detectionEvent,
            browser: { method: 'onDetectionJobState' },
            lazy: 'forwarded',
        },
        onSettingsChanged: {
            kind: 'event',
            payload: settingsChange,
            browser: { method: 'onSettingsChanged' },
            lazy: 'forwarded',
        },
    },
});

export type IScanCleanupPlatformCapability = TFeatureCapability<typeof SCAN_CLEANUP_PLATFORM_FEATURE>;

export interface IScanCleanupPreviewCapability {
    preview: (request: IScanCleanupPreviewRequest) => Promise<TScanCleanupPreviewWireResult>;
    cancelPreview: (request: IScanCleanupPreviewCancelRequest) => Promise<boolean>;
    onPreviewRaw: (listener: (event: IScanCleanupRawPreviewEvent) => void) => () => void;
}

export type IScanCleanupCapability = IScanCleanupPlatformCapability & IScanCleanupPreviewCapability;

/**
 * Which Scan Cleanup operations a platform can run. Controls for an
 * unsupported operation, and the automatic callers behind them, stay off
 * rather than failing.
 */
export type IScanCleanupSupport = v.InferOutput<typeof supportResult>;

export { FULL_SCAN_CLEANUP_SUPPORT } from '@contracts/platformFeatureTransport';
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
export type IScanCleanupInvokeMap = TFeatureInvokeMap<typeof SCAN_CLEANUP_PLATFORM_FEATURE>;
export type IScanCleanupEventMap = TFeatureEventMap<typeof SCAN_CLEANUP_PLATFORM_FEATURE>;
