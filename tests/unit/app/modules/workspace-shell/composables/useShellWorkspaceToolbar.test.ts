import {describe, expect, it} from 'vitest';
import {computed, ref, shallowRef} from 'vue';
import {useShellWorkspaceToolbar} from '@app/modules/workspace-shell/composables/useShellWorkspaceToolbar';
import {createDefaultWorkspaceToolbarSnapshot} from '@app/types/workspaceExpose';
import type {IWorkspaceToolbarSnapshot} from '@app/types/workspaceExpose';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken, type IDocumentRevisionInfo} from '@contracts/documentRevision';
import {requireEpochMs} from '@contracts/timestamps';
import {
    createWorkspaceDocumentController,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';

function createSnapshot(overrides: Partial<IWorkspaceToolbarSnapshot> = {}): IWorkspaceToolbarSnapshot {
    return {
        ...createDefaultWorkspaceToolbarSnapshot(),
        ...overrides,
    };
}

function createSession(snapshot: Partial<IWorkspaceToolbarSnapshot> = {}, revisionInfo: IDocumentRevisionInfo | null = null) {
    const session = createWorkspaceDocumentController({tabId: 'tab-1'});
    session.commitFile({
        originalPath: requireDocumentRef('/docs/paper.pdf'),
        isDjvu: false,
        revisionInfo,
    });
    session.getView('tab-1')?.publishToolbarSnapshot(createSnapshot(snapshot));
    return session;
}

function createToolbarOptions(overrides: Partial<Omit<Parameters<typeof useShellWorkspaceToolbar>[0], 'activeDocumentView'>> = {}) {
    const activeDocumentSession = overrides.activeDocumentSession ?? shallowRef<IWorkspaceDocumentController | null>(null);
    return {
        hasWorkspaceToolbarContent: ref(false),
        fallbackToolbar: ref(null),
        workspaceToolbar: ref(null),
        assistantToggleShown: ref(false),
        isToolbarHidden: () => false,
        ...overrides,
        activeDocumentSession,
        activeDocumentView: computed(() => activeDocumentSession.value?.getView('tab-1') ?? null),
    };
}

describe('useShellWorkspaceToolbar', () => {
    it('reads toolbar state from the active tab controller', () => {
        const activeDocumentSession = shallowRef<IWorkspaceDocumentController | null>(
            createSession({
                hasPdf: true,
                toolbarHasPdf: true,
                canSave: true,
                currentPage: 12,
                totalPages: 80,
                zoom: 1.5,
                effectiveZoom: 1.5,
            }),
        );

        const toolbar = useShellWorkspaceToolbar(createToolbarOptions({activeDocumentSession}));

        expect(toolbar.shellToolbarSnapshot.value).toMatchObject({
            hasPdf: true,
            canSave: true,
            currentPage: 12,
            totalPages: 80,
            zoom: 1.5,
            effectiveZoom: 1.5,
        });
        expect(toolbar.shellToolbarHasPdf.value).toBe(true);
    });

    it('publishes the active working copy identity for the fallback OCR toolbar', () => {
        const documentIdentity: IDocumentRevisionInfo = {
            version: 1,
            documentRef: requireDocumentRef('/tmp/working-copy.pdf'),
            authority: 'electron-working-copy',
            contentRevision: 4,
            mintedAt: requireEpochMs(1),
            token: requireDocumentRevisionToken('revision-4'),
        };
        const activeDocumentSession = shallowRef<IWorkspaceDocumentController | null>(createSession({hasPdf: true}, documentIdentity));

        const toolbar = useShellWorkspaceToolbar(createToolbarOptions({activeDocumentSession}));

        expect(toolbar.shellToolbarOcrWorkingCopyPath.value).toBe('/tmp/working-copy.pdf');
        expect(toolbar.shellToolbarOcrDocumentRevision.value).toBe('revision-4');
    });

    it('updates when the active tab changes', () => {
        const activeDocumentSession = shallowRef<IWorkspaceDocumentController | null>(
            createSession({
                hasPdf: true,
                canSave: false,
            }),
        );
        const toolbar = useShellWorkspaceToolbar(createToolbarOptions({activeDocumentSession}));

        activeDocumentSession.value = createSession({
            hasPdf: true,
            canSave: true,
        });

        expect(toolbar.shellToolbarSnapshot.value.canSave).toBe(true);
    });
});
