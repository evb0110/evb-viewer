import type { IDebugLogEntry } from '@contracts/electronApiCommon';
import {
    parseClientDiagnosticsPreference,
    type IDiagnosticsRendererCapability,
    type IDiagnosticsStartupPolicy,
} from '@contracts/diagnostics/diagnosticsPreference';
import { isRecord } from '@contracts/runtimeGuards';
import type { IWindowCloseRequest, IWindowCloseResponse } from '@contracts/systemPlatformFeature';
import { parseRequestId, type TRequestId } from '@contracts/shared';

export const CORE_IPC_CHANNELS = {
    rendererReady: 'app:rendererReady',
    // Registered and exposed only in isolated automation sessions.
    activateMenuItemForAutomation: 'automation:activateMenuItem',
    quitForAutomation: 'automation:quit',
} as const;

export const CORE_IPC_EVENT_CHANNELS = {
    menuCheckForUpdates: 'menu:checkForUpdates',
    debugLog: 'debug:log',
    shutdownSaveFlushRequest: 'shutdown:saveFlushRequest',
    windowCloseRequest: 'window:closeRequest',
} as const;

export const CORE_IPC_SEND_CHANNELS = {
    ipcInvokeCanceled: 'ipc:invokeCanceled',
    rendererLog: 'renderer:log',
    shutdownSaveFlushResult: 'shutdown:saveFlushResult',
    windowCloseResponse: 'window:closeResponse',
} as const;

/**
 * `ipcRenderer.invoke` carries no metadata beside the handler's own arguments,
 * so a timed invoke appends its request id as a trailing argument under this
 * field. `createValidatedIpcMainRegistrar` strips it before the channel's own
 * decoder runs, and the renderer names the same id on `ipc:invokeCanceled`.
 */
export const IPC_INVOKE_REQUEST_ID_FIELD = '__evbIpcInvokeRequestId';
export const IPC_INVOKE_CANCEL_REASON_FIELD = '__evbIpcInvokeCancelReason';
export type TIpcInvokeCancelKind = 'abort' | 'timeout';

export function decodeIpcInvokeRequestId(value: unknown): TRequestId | null {
    if (!isRecord(value) || Object.keys(value).length !== 1) {
        return null;
    }
    return parseRequestId(value[IPC_INVOKE_REQUEST_ID_FIELD]);
}

export function decodeIpcInvokeCancelPayload(value: unknown): {
    requestId: TRequestId;
    kind: TIpcInvokeCancelKind;
} | null {
    if (!isRecord(value)) {
        return null;
    }
    const keys = Object.keys(value);
    if (keys.length === 1) {
        const requestId = parseRequestId(value[IPC_INVOKE_REQUEST_ID_FIELD]);
        return requestId === null
            ? null
            : {
                  requestId,
                  kind: 'abort',
              };
    }
    if (keys.length === 2 && Object.hasOwn(value, IPC_INVOKE_REQUEST_ID_FIELD) && Object.hasOwn(value, IPC_INVOKE_CANCEL_REASON_FIELD)) {
        const requestId = parseRequestId(value[IPC_INVOKE_REQUEST_ID_FIELD]);
        const reason = value[IPC_INVOKE_CANCEL_REASON_FIELD];
        if (requestId !== null && (reason === 'abort' || reason === 'timeout')) {
            return {
                requestId,
                kind: reason,
            };
        }
    }
    return null;
}

export const APP_VERSION_ARGUMENT_PREFIX = '--evb-app-version=';
export const DIAGNOSTICS_POLICY_ARGUMENT_PREFIX = '--evb-diagnostics-policy=';
export type { IDiagnosticsStartupPolicy } from '@contracts/diagnostics/diagnosticsPreference';

const STARTUP_APP_VERSION_PATTERN = /^[0-9A-Za-z][0-9A-Za-z.+-]{0,127}$/u;

export function decodeStartupAppVersion(value: unknown): string | null {
    if (typeof value !== 'string') {
        return null;
    }
    const trimmed = value.trim();
    return STARTUP_APP_VERSION_PATTERN.test(trimmed) ? trimmed : null;
}

export function encodeAppVersionArgument(version: string) {
    const normalized = decodeStartupAppVersion(version);
    if (normalized === null) {
        throw new Error(`Invalid startup application version: ${version}`);
    }
    const encoded = Buffer.from(JSON.stringify(normalized), 'utf8').toString('base64url');
    return `${APP_VERSION_ARGUMENT_PREFIX}${encoded}`;
}

export type IPreloadDiagnosticsApi = IDiagnosticsRendererCapability;

export interface ICoreEventMap {
    [CORE_IPC_EVENT_CHANNELS.menuCheckForUpdates]: undefined;
    [CORE_IPC_EVENT_CHANNELS.debugLog]: IDebugLogEntry;
    [CORE_IPC_EVENT_CHANNELS.shutdownSaveFlushRequest]: IShutdownSaveFlushRequest;
    [CORE_IPC_EVENT_CHANNELS.windowCloseRequest]: IWindowCloseRequest;
}

export function createDiagnosticsStartupPolicy(value: unknown): Readonly<IDiagnosticsStartupPolicy> {
    return Object.freeze({ mode: parseClientDiagnosticsPreference(value) });
}

export function encodeDiagnosticsPolicyArgument(value: unknown) {
    const encoded = Buffer.from(JSON.stringify(createDiagnosticsStartupPolicy(value)), 'utf8').toString('base64url');
    return `${DIAGNOSTICS_POLICY_ARGUMENT_PREFIX}${encoded}`;
}

export interface IShutdownSaveFlushRequest {
    requestId: TRequestId;
}

export interface IShutdownSaveFlushResult {
    callbackCount: number;
    requestId: TRequestId;
    dirtyWorkingCopyPaths?: string[];
    error?: string;
    flushedWorkingCopyPaths?: string[];
}

function decodeShutdownPathList(value: unknown) {
    if (value === undefined) {
        return undefined;
    }
    if (!Array.isArray(value) || value.length > 1_024) {
        return null;
    }
    const paths = value.filter((path): path is string => typeof path === 'string' && path.trim().length > 0 && path.length <= 16_384);
    return paths.length === value.length ? paths : null;
}

export function decodeShutdownSaveFlushResult(value: unknown): IShutdownSaveFlushResult | null {
    const requestId = isRecord(value) ? parseRequestId(value.requestId) : null;
    if (
        !isRecord(value) ||
        requestId === null ||
        requestId.length > 256 ||
        !Number.isSafeInteger(value.callbackCount) ||
        (value.callbackCount as number) < 0 ||
        (value.callbackCount as number) > 1_024 ||
        (value.error !== undefined && (typeof value.error !== 'string' || value.error.length > 16_384))
    ) {
        return null;
    }
    const dirtyWorkingCopyPaths = decodeShutdownPathList(value.dirtyWorkingCopyPaths);
    const flushedWorkingCopyPaths = decodeShutdownPathList(value.flushedWorkingCopyPaths);
    if (dirtyWorkingCopyPaths === null || flushedWorkingCopyPaths === null) {
        return null;
    }
    return {
        callbackCount: value.callbackCount as number,
        requestId,
        ...(dirtyWorkingCopyPaths === undefined ? {} : { dirtyWorkingCopyPaths }),
        ...(flushedWorkingCopyPaths === undefined ? {} : { flushedWorkingCopyPaths }),
        ...(typeof value.error === 'string' ? { error: value.error } : {}),
    };
}

export function decodeWindowCloseRequest(value: unknown): IWindowCloseRequest | null {
    const requestId = isRecord(value) ? parseRequestId(value.requestId) : null;
    if (!isRecord(value) || requestId === null || requestId.length > 256) {
        return null;
    }

    return { requestId };
}

export function decodeWindowCloseResponse(value: unknown): IWindowCloseResponse | null {
    const requestId = isRecord(value) ? parseRequestId(value.requestId) : null;
    if (!isRecord(value) || requestId === null || requestId.length > 256) {
        return null;
    }

    if (value.decision === 'save' || value.decision === 'discard' || value.decision === 'cancel') {
        return {
            decision: value.decision,
            requestId,
        };
    }

    if (value.status === 'acknowledged') {
        return {
            requestId,
            status: 'acknowledged',
        };
    }

    if (
        value.status !== 'unavailable' ||
        (value.reason !== 'no-handler' &&
            value.reason !== 'multiple-handlers' &&
            value.reason !== 'handler-error' &&
            value.reason !== 'invalid-decision')
    ) {
        return null;
    }

    return {
        requestId,
        status: 'unavailable',
        reason: value.reason,
    };
}
