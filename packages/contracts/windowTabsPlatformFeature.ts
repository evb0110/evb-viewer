import type { TPaneDirection } from '@contracts/editorPanes';
import type { IWorkspaceCheckpoint, IWorkspaceCheckpointAnnotationRecovery } from '@contracts/workspaceCheckpoint';

/** The browser window records its layout itself; desktop checkpoints are main-owned. */
export interface IBrowserWorkspaceRecoveryCapability {
    /** Stores this window's tabs, panes and views; a workspace naming no document keeps none. */
    save(checkpoint: IWorkspaceCheckpoint): Promise<void>;
}

/**
 * What a renderer reports on `app:rendererReady`: its shell accepts input, or
 * its startup failed and it shows the failure itself.
 */
export type TRendererReportedStartupPhase =
    | { phase: 'shell-interactive' }
    | {
          phase: 'failed';
          reason: 'renderer-error';
      };

/** A window's startup phase; main adds the failures only it can observe. */
export type TRendererStartupPhase =
    | TRendererReportedStartupPhase
    | {
          phase: 'failed';
          reason: 'load-failed' | 'renderer-gone' | 'timed-out';
      };

export type TRendererStartupFailure = Extract<TRendererStartupPhase, { phase: 'failed' }>;

export interface IWindowTabsCapability {
    saveWorkspaceCheckpoint?: (checkpoint: IWorkspaceCheckpoint) => Promise<boolean>;
    // False: the drafts were captured on a revision that is no longer current, and are sent again for the new one.
    setDocumentDrafts: (recovery: IWorkspaceCheckpointAnnotationRecovery) => Promise<boolean>;
    discardWorkspaceCheckpoint: () => Promise<string>;
    resumeWorkspaceCheckpoint: (token: string) => Promise<void>;
    claimWorkspaceCheckpoint: () => Promise<IWorkspaceCheckpoint | null>;
    acknowledgeWorkspaceCheckpoint: () => Promise<void>;
    onMenuNewTab: (callback: () => void) => () => void;
    onMenuCloseTab: (callback: () => void) => () => void;
    onMenuSplitEditor: (callback: (payload: TPaneDirection) => void) => () => void;
    notifyRendererReady: (phase: TRendererReportedStartupPhase) => void;
    browserRecovery?: IBrowserWorkspaceRecoveryCapability;
}
