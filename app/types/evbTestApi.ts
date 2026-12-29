import type { TDocumentRef } from '@contracts/documentRef';
import type { TPaneDirection } from '@contracts/editorPanes';
import type { ITypedStagedArtifact } from '@contracts/stagedArtifacts';
import type {
    IEvbAutomationEvent,
    TEvbAutomationEventListener,
    TEvbAutomationEventPredicate,
    TEvbAutomationEventType,
} from '@app/types/evbAutomationEvents';
import type { IWorkspaceAutomationStateSnapshot, IWorkspaceExpose, IWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';

export interface IEvbTestCommandResult<TResult = unknown> {
    called: boolean;
    value: TResult | null;
}

interface IEvbTestWorkspaceSummary {
    automationStateKeys: string[];
    exposedKeys: string[];
    isActive: boolean;
    tabId: string;
    toolbarSnapshot: IWorkspaceToolbarSnapshot | null;
}

export interface IEvbTestWorkspaceDebugState {
    activeTabId: string | null;
    activeToolbarSnapshot: IWorkspaceToolbarSnapshot | null;
    activeWorkspaceState: IWorkspaceAutomationStateSnapshot | Record<string, never>;
    workspaceCount: number;
    workspaces: IEvbTestWorkspaceSummary[];
}

export interface IEvbTestApi {
    callActiveWorkspaceCommand: <TResult = unknown>(commandName: string, args?: unknown[]) => Promise<IEvbTestCommandResult<TResult>>;
    callActiveWorkspaceSyncCommand: <TResult = unknown>(commandName: string, args?: unknown[]) => IEvbTestCommandResult<TResult>;
    collectWorkspaceDebugState: () => IEvbTestWorkspaceDebugState;
    getAutomationEvents: () => IEvbAutomationEvent[];
    getActiveTabId: () => string | null;
    getActiveToolbarSnapshot: () => IWorkspaceToolbarSnapshot | null;
    getActiveWorkspaceHandle: () => IWorkspaceExpose | null;
    isStartupOpenClaimPending: () => boolean;
    onAutomationEvent: (cb: TEvbAutomationEventListener) => () => void;
    openFile: (path: TDocumentRef) => Promise<boolean>;
    openFiles: (paths: TDocumentRef[]) => Promise<void>;
    readActiveWorkspaceStateValues: <TValues extends Record<string, unknown> = Record<string, unknown>>(propertyNames: string[]) => TValues;
    /** New Pane: an empty pane beside the active one. */
    openNewPane: (direction: TPaneDirection) => Promise<void>;
    waitForAutomationEvent: (
        type: TEvbAutomationEventType,
        predicate?: TEvbAutomationEventPredicate,
        timeoutMs?: number,
    ) => Promise<IEvbAutomationEvent>;
    waitForActiveDocumentOpenSettled: () => Promise<boolean>;
}

declare global {
    interface Window {
        __beforeOcrResultForAutomation?: () => Promise<void>;
        __allowRendererFileOpenForAutomation?: (path: TDocumentRef) => Promise<boolean>;
        __evbTestApi?: IEvbTestApi;
        __stagedPdfNativeMutationCommitBarrierForAutomation?: (stagedArtifact: ITypedStagedArtifact) => Promise<void> | void;
        __openFileDirect?: (path: TDocumentRef) => Promise<boolean>;
        __handleSave?: () => Promise<unknown>;
        __appReady?: boolean;
        __appReadyAt?: number;
        __logLevel?: unknown;
    }
}
