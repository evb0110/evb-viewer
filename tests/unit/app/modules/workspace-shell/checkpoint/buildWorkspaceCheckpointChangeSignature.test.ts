// @vitest-environment happy-dom
import { describe, expect, it } from 'vitest';
import { ref, shallowRef } from 'vue';
import type { IEditorPaneState, TEditorLayoutNode, TPaneId } from '@contracts/editorPanes';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requirePaneId } from '@contracts/editorPanes';
import type { TTabId } from '@contracts/windowTabs';
import { requireTabId } from '@contracts/windowTabs';
import type { IWorkspaceExpose } from '@app/types/workspaceExpose';
import { createDefaultWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { setTestDocumentDirty } from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';
import { buildWorkspaceCheckpointChangeSignature } from '@app/modules/workspace-shell/checkpoint/buildWorkspaceCheckpointChangeSignature';
import {
    buildWorkspaceCheckpoint,
    WorkspaceCheckpointCaptureError,
} from '@app/modules/workspace-shell/checkpoint/buildWorkspaceCheckpoint';

function createSession(tabId: string) {
    return createWorkspaceDocumentController({
        tabId,
        assignment: {
            fileName: `${tabId}.pdf`,
            originalPath: null,
            isDirty: false,
            isDjvu: false,
        },
    });
}

function toolbar(overrides: Partial<ReturnType<typeof createDefaultWorkspaceToolbarSnapshot>>) {
    return {
        ...createDefaultWorkspaceToolbarSnapshot(),
        ...overrides,
    };
}

function createSignatureOptions() {
    const pane: IEditorPaneState = {
        paneId: requirePaneId('pane-1'),
        tabIds: [requireTabId('tab-a'), requireTabId('tab-b')],
        activeTabId: requireTabId('tab-a'),
    };
    return {
        panes: ref([pane]),
        tabs: ref([{ id: 'tab-a' }, { id: 'tab-b' }]),
        layout: ref<TEditorLayoutNode | null>(null),
        activePaneId: ref<TPaneId | null>(requirePaneId('pane-1')),
        activeTabId: ref<TTabId | null>(requireTabId('tab-a')),
        documentSessionsByTabId: shallowRef({
            'tab-a': createSession('tab-a'),
            'tab-b': createSession('tab-b'),
        }),
        getPaneByTabId: (): IEditorPaneState | null => pane,
    };
}

describe('buildWorkspaceCheckpointChangeSignature', () => {
    it('tracks toolbar view state the checkpoint persists', () => {
        const options = createSignatureOptions();
        const session = options.documentSessionsByTabId.value['tab-a'];
        session.getView('tab-a')?.publishToolbarSnapshot(
            toolbar({
                hasPdf: true,
                currentPage: 7,
                totalPages: 30,
            }),
        );
        const before = buildWorkspaceCheckpointChangeSignature(options);
        session.getView('tab-a')?.publishToolbarSnapshot(
            toolbar({
                hasPdf: true,
                currentPage: 8,
                totalPages: 30,
            }),
        );
        const after = buildWorkspaceCheckpointChangeSignature(options);
        expect(after.tabSignatures.get('tab-a')).not.toBe(before.tabSignatures.get('tab-a'));
    });

    it('tracks tab dirtiness, mount state, and pane membership', () => {
        const options = createSignatureOptions();
        const base = buildWorkspaceCheckpointChangeSignature(options);

        const session = options.documentSessionsByTabId.value['tab-a'];
        setTestDocumentDirty(session, true);
        const afterDirty = buildWorkspaceCheckpointChangeSignature(options);
        expect(afterDirty.tabSignatures.get('tab-a')).not.toBe(base.tabSignatures.get('tab-a'));
        expect(afterDirty.tabSignatures.get('tab-b')).toBe(base.tabSignatures.get('tab-b'));

        setTestDocumentDirty(session, false);
        const workspace = { getToolbarSnapshot: createDefaultWorkspaceToolbarSnapshot } as IWorkspaceExpose;
        session.attachWorkspace('tab-a', workspace);
        const afterMount = buildWorkspaceCheckpointChangeSignature(options);
        expect(afterMount.tabSignatures.get('tab-a')).not.toBe(base.tabSignatures.get('tab-a'));

        session.detachWorkspace('tab-a', workspace);
        const detachedOptions = {
            ...options,
            getPaneByTabId: (): IEditorPaneState | null => null,
        };
        const afterPaneChange = buildWorkspaceCheckpointChangeSignature(detachedOptions);
        expect(afterPaneChange.tabSignatures.get('tab-a')).not.toBe(base.tabSignatures.get('tab-a'));
    });

    it('tracks live document refs owned by a mounted workspace', () => {
        const options = createSignatureOptions();
        let originalPath: TDocumentRef | null = null;
        const workspace = { getToolbarSnapshot: createDefaultWorkspaceToolbarSnapshot } as IWorkspaceExpose;
        workspace.getWorkspaceDocumentRefs = () => ({
            sourceRef: originalPath,
            workingCopyRef: null,
            requiresSaveAsOnFirstSave: false,
        });
        options.documentSessionsByTabId.value['tab-a'].attachWorkspace('tab-a', workspace);
        const before = buildWorkspaceCheckpointChangeSignature(options);

        originalPath = requireDocumentRef('/restored.pdf');
        const after = buildWorkspaceCheckpointChangeSignature(options);

        expect(after.tabSignatures.get('tab-a')).not.toBe(before.tabSignatures.get('tab-a'));
        expect(after.workspace).not.toBe(before.workspace);
    });
});

describe('buildWorkspaceCheckpointChangeSignature structure across views', () => {
    it("keeps the structure while a clean tab's view mounts, unmounts or reports refs, and changes it when a tab moves or closes", () => {
        const options = createSignatureOptions();
        const session = options.documentSessionsByTabId.value['tab-a'];
        const base = buildWorkspaceCheckpointChangeSignature(options);
        let workingCopy: TDocumentRef | null = null;
        const workspace = { getToolbarSnapshot: createDefaultWorkspaceToolbarSnapshot } as IWorkspaceExpose;
        workspace.getWorkspaceDocumentRefs = () => ({
            sourceRef: null,
            workingCopyRef: workingCopy,
            requiresSaveAsOnFirstSave: false,
        });

        // A memory policy unmounts background views on every tab switch.
        session.attachWorkspace('tab-a', workspace);
        const mounted = buildWorkspaceCheckpointChangeSignature(options);
        expect(mounted.workspace).not.toBe(base.workspace);
        expect(mounted.structure).toBe(base.structure);
        workingCopy = requireDocumentRef('/working.pdf');
        expect(buildWorkspaceCheckpointChangeSignature(options).structure).toBe(base.structure);
        session.detachWorkspace('tab-a', workspace);
        expect(buildWorkspaceCheckpointChangeSignature(options).structure).toBe(base.structure);

        const otherPane: IEditorPaneState = {
            paneId: requirePaneId('pane-2'),
            tabIds: [requireTabId('tab-a')],
            activeTabId: requireTabId('tab-a'),
        };
        expect(
            buildWorkspaceCheckpointChangeSignature({
                ...options,
                getPaneByTabId: () => otherPane,
            }).structure,
        ).not.toBe(base.structure);

        options.tabs.value = [{ id: 'tab-a' }];
        expect(buildWorkspaceCheckpointChangeSignature(options).structure).not.toBe(base.structure);
    });
});

describe('buildWorkspaceCheckpoint', () => {
    it('fails closed when a mounted workspace snapshot cannot be captured', () => {
        const options = createSignatureOptions();
        const workspace = { getToolbarSnapshot: createDefaultWorkspaceToolbarSnapshot } as IWorkspaceExpose;
        workspace.getWorkspaceDocumentRefs = () => {
            throw new Error('snapshot unavailable');
        };
        options.documentSessionsByTabId.value['tab-a'].attachWorkspace('tab-a', workspace);

        let error: unknown;
        try {
            buildWorkspaceCheckpoint(options);
        } catch (caught) {
            error = caught;
        }

        expect(error).toBeInstanceOf(WorkspaceCheckpointCaptureError);
        expect(error).toHaveProperty('message', expect.stringContaining('tab tab-a'));
    });
});
