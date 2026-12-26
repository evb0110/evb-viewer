import type { Ref } from 'vue';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type { useEditorPanesManager } from '@app/modules/workspace-shell/composables/useEditorPanesManager';
import { tryOnScopeDispose } from '@vueuse/core';
import { withTimeout } from 'es-toolkit/promise';
import { getSystemCapability } from '@app/utils/getSystemCapability';
import { BrowserLogger } from '@app/utils/browserLogger';
import { useWorkspaceCrashCheckpoint } from '@app/modules/workspace-shell/checkpoint/useWorkspaceCrashCheckpoint';
import { useBrowserWorkspaceRecovery } from '@app/modules/workspace-shell/checkpoint/useBrowserWorkspaceRecovery';

interface IAppShellResilienceOptions {
    documentSessionsByTabId: Ref<Record<string, IWorkspaceDocumentController>>;
    editorPanesManager: ReturnType<typeof useEditorPanesManager>;
}

// The renderer's shutdown flush shares a 2.5 s budget with the other save-flush
// handlers, so this write must return well inside it.
const SHUTDOWN_CHECKPOINT_WRITE_TIMEOUT_MS = 1_000;

export const useAppShellResilience = (options: IAppShellResilienceOptions, isStartupOpenClaimPending: Ref<boolean>) => {
    // The browser records its layout through its own recovery below. Of the crash
    // checkpoint only the shutdown flush of document drafts runs here (Android).
    const crashCheckpoint = useWorkspaceCrashCheckpoint({
        ...options.editorPanesManager,
        ...options,
        enabled: shallowRef(false),
        isStartupOpenClaimPending,
    });
    useBrowserWorkspaceRecovery({
        ...options.editorPanesManager,
        ...options,
        enabled: computed(() => !isStartupOpenClaimPending.value),
    });
    // A termination signal can arrive while a document's drafts commit or inside
    // the layout's debounce window. Finish both before the process exits. A user
    // Quit closes its windows through the Save/Discard decision first, so this
    // flush reaches no renderer then. The write is capped below the renderer
    // flush budget, and a failed write is logged rather than reported as a
    // failed flush, so it never holds the shutdown.
    tryOnScopeDispose(
        getSystemCapability().onShutdownSaveFlushRequest(async () => {
            try {
                await withTimeout(() => crashCheckpoint.flushNow(), SHUTDOWN_CHECKPOINT_WRITE_TIMEOUT_MS);
            } catch (error) {
                BrowserLogger.error(
                    'workspace',
                    'Failed to write the crash checkpoint during shutdown',
                    { error },
                    { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
                );
            }
            return {};
        }),
    );
    return crashCheckpoint;
};
