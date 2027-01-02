import { computed, type Ref } from 'vue';
import {
    getDocumentWorkspace,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type { useEditorPanesManager } from '@app/modules/workspace-shell/composables/useEditorPanesManager';
import { tryOnScopeDispose } from '@vueuse/core';
import { withTimeout } from 'es-toolkit/promise';
import { getSystemCapability } from '@app/utils/getSystemCapability';
import { BrowserLogger } from '@app/utils/browserLogger';
import { useBrowserWorkspaceRecovery } from '@app/modules/workspace-shell/checkpoint/useBrowserWorkspaceRecovery';

interface IAppShellResilienceOptions {
    documentSessionsByTabId: Ref<Record<string, IWorkspaceDocumentController>>;
    editorPanesManager: ReturnType<typeof useEditorPanesManager>;
    hasRunningOperation?: () => boolean;
}

// The renderer's shutdown flush shares a 2.5 s budget with the other save-flush
// handlers, so this write must return well inside it.
const SHUTDOWN_CHECKPOINT_WRITE_TIMEOUT_MS = 1_000;

export const useAppShellResilience = (options: IAppShellResilienceOptions, isStartupOpenClaimPending: Ref<boolean>) => {
    const { hasRunningOperation, ...recoveryOptions } = options;
    useBrowserWorkspaceRecovery({
        ...recoveryOptions.editorPanesManager,
        ...recoveryOptions,
        enabled: computed(() => !isStartupOpenClaimPending.value),
    });
    // A termination signal can arrive while a document's drafts commit. Finish
    // committing drafts before the process exits. The flush is capped below the
    // renderer flush budget, and a failed write is logged rather than reported
    // as a failed flush, so it never holds the shutdown.
    tryOnScopeDispose(
        getSystemCapability().onShutdownSaveFlushRequest(async () => {
            try {
                await withTimeout(
                    () =>
                        Promise.all(
                            // Linked tabs share one document, which commits its drafts once.
                            [...new Set(Object.values(options.documentSessionsByTabId.value))].map((session) =>
                                getDocumentWorkspace(session)?.commitDocumentDrafts?.(),
                            ),
                        ),
                    SHUTDOWN_CHECKPOINT_WRITE_TIMEOUT_MS,
                );
            } catch (error) {
                BrowserLogger.error(
                    'workspace',
                    'Failed to write the crash checkpoint during shutdown',
                    { error },
                    { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
                );
            }
            return hasRunningOperation?.() === true ? { hasRunningOperation: true } : {};
        }),
    );
};
