import { afterEach, describe, expect, it } from 'vitest';
import type { IAgentTabSnapshot, IAgentWorkspaceSnapshot, TAgentWorkspaceCommandTarget } from '@contracts/agent';
import { requireDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo } from '@contracts/documentRevision';
import {
    allocateAssistantTurnGeneration,
    assertAssistantMcpSnapshotMatchesScope,
    clearAssistantMcpSessionScope,
    getAssistantMcpSessionScope,
    issueAssistantMcpToken,
    projectAssistantMcpWorkspaceSnapshot,
    resolveAssistantMcpSessionScope,
    resolveSessionKeyByMcpToken,
    revokeAssistantMcpToken,
    setActiveAssistantMcpSessionScope,
} from '@electron/features/agent/assistantMcpSessionScope';
import type { IAssistantSessionScopeBinding } from '@electron/features/agent/assistantMcpSessionScope';
import { requireDocumentInstanceId } from '@contracts/documentInstanceId';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireEpochMs, requireIsoTimestamp } from '@contracts/timestamps';
import { requirePaneId } from '@contracts/editorPanes';
import { requireSessionId } from '@contracts/shared';
import { requireTabId } from '@contracts/windowTabs';

const documentIdentity = {
    version: 1,
    documentRef: requireDocumentRef('/tmp/a.pdf'),
    authority: 'electron-working-copy',
    contentRevision: 3,
    token: requireDocumentRevisionToken('revision-token-a'),
    mintedAt: requireEpochMs(123),
} satisfies IDocumentRevisionInfo;

const binding = {
    sessionKey: 'codex:document:/tmp/a.pdf',
    scopeKey: 'document:/tmp/a.pdf',
    provider: 'codex',
    turnGeneration: 4,
    windowId: 42,
    tabId: requireTabId('tab-a'),
    documentSessionKey: 'document:/tmp/a.pdf',
    documentInstanceId: requireDocumentInstanceId('instance-a'),
    documentRef: requireDocumentRef('/tmp/a.pdf'),
    documentIdentity,
} satisfies IAssistantSessionScopeBinding;

const commandTarget = {
    kind: 'revision',
    tabId: requireTabId('tab-a'),
    sessionId: requireSessionId('session-a'),
    documentRef: requireDocumentRef('/tmp/a.pdf'),
    documentInstanceId: requireDocumentInstanceId('instance-a'),
    sessionRevision: 7,
    documentRevisionToken: requireDocumentRevisionToken('revision-token-a'),
} satisfies TAgentWorkspaceCommandTarget;

function createTab(patch: Partial<IAgentTabSnapshot> = {}): IAgentTabSnapshot {
    return {
        tabId: requireTabId('tab-a'),
        paneId: requirePaneId('pane-a'),
        fileName: 'a.pdf',
        originalPath: requireDocumentRef('/tmp/a.pdf'),
        kind: 'pdf',
        isDirty: false,
        workspaceAttached: true,
        hasPdf: true,
        isDjvu: false,
        isOpeningDocument: false,
        hasOpenError: false,
        currentPage: 1,
        totalPages: 2,
        readiness: {
            status: 'ready',
            reasons: [],
            recommendations: [],
        },
        documentSessionKey: 'document:/tmp/a.pdf',
        documentInstanceId: requireDocumentInstanceId('instance-a'),
        documentIdentity,
        commandTarget,
        ...patch,
    };
}

function createSnapshot(tab: IAgentTabSnapshot = createTab()): IAgentWorkspaceSnapshot {
    return {
        capturedAt: requireIsoTimestamp('2026-01-01T00:00:00.000Z'),
        activePaneId: requirePaneId('pane-a'),
        activeTabId: tab.tabId,
        summary: {
            mode: 'open-document',
            activeDocument: {
                tabId: tab.tabId,
                paneId: tab.paneId,
                fileName: tab.fileName,
                originalPath: tab.originalPath,
                kind: tab.kind,
                documentIdentity: tab.documentIdentity ?? null,
                ...(tab.documentSessionKey === undefined ? {} : { documentSessionKey: tab.documentSessionKey }),
                ...(tab.documentInstanceId === undefined ? {} : { documentInstanceId: tab.documentInstanceId }),
                ...(tab.commandTarget === undefined ? {} : { commandTarget: tab.commandTarget }),
            },
            documentCount: 1,
            recentFileCount: 0,
            recentFilesResolved: true,
        },
        panes: [
            {
                paneId: requirePaneId('pane-a'),
                tabIds: [tab.tabId],
                activeTabId: tab.tabId,
            },
        ],
        tabs: [tab],
        recentFiles: [],
        layout: null,
    };
}

describe('assistantMcpSessionScope', () => {
    afterEach(() => {
        clearAssistantMcpSessionScope();
    });

    it('rejects internal MCP resolution without an active assistant binding', () => {
        expect(() => resolveAssistantMcpSessionScope()).toThrow('No active assistant turn');
    });

    it('rejects explicit window ids that do not match the active assistant binding', () => {
        setActiveAssistantMcpSessionScope(binding);

        expect(() => resolveAssistantMcpSessionScope(41)).toThrow('different window');
        expect(resolveAssistantMcpSessionScope(42)).toMatchObject({
            sessionKey: binding.sessionKey,
            windowId: 42,
        });
    });

    it('validates the bound tab and document revision identity', () => {
        setActiveAssistantMcpSessionScope(binding);
        const staleIdentity = {
            ...documentIdentity,
            token: requireDocumentRevisionToken('revision-token-b'),
        } satisfies IDocumentRevisionInfo;

        expect(() => assertAssistantMcpSnapshotMatchesScope(createSnapshot(), binding)).not.toThrow();
        expect(() =>
            assertAssistantMcpSnapshotMatchesScope(createSnapshot(createTab({ documentIdentity: staleIdentity })), binding),
        ).toThrow('document changed');
        expect(() => assertAssistantMcpSnapshotMatchesScope(createSnapshot(createTab({ tabId: requireTabId('tab-b') })), binding)).toThrow(
            'document tab is no longer open',
        );
    });

    it('rejects a same-revision assistant snapshot when the document instance changed', () => {
        const scopedBinding = {
            ...binding,
            commandTarget,
        } satisfies IAssistantSessionScopeBinding;

        expect(() =>
            assertAssistantMcpSnapshotMatchesScope(
                createSnapshot(
                    createTab({
                        documentInstanceId: requireDocumentInstanceId('instance-b'),
                        commandTarget: {
                            ...commandTarget,
                            documentInstanceId: requireDocumentInstanceId('instance-b'),
                        },
                    }),
                ),
                scopedBinding,
            ),
        ).toThrow('document changed');
    });

    it('sets and clears active bindings by session key', () => {
        setActiveAssistantMcpSessionScope(binding);
        expect(resolveAssistantMcpSessionScope().sessionKey).toBe(binding.sessionKey);

        clearAssistantMcpSessionScope('other-session');
        expect(resolveAssistantMcpSessionScope().sessionKey).toBe(binding.sessionKey);

        clearAssistantMcpSessionScope(binding.sessionKey);
        expect(() => resolveAssistantMcpSessionScope()).toThrow('No active assistant turn');
    });

    it('projects a multi-tab window snapshot down to only the bound tab even when another tab is active', () => {
        const tabA = createTab({ tabId: requireTabId('tab-a'), fileName: 'a.pdf' });
        const tabB = createTab({
            tabId: requireTabId('tab-b'),
            fileName: 'b.pdf',
            originalPath: requireDocumentRef('/tmp/b.pdf'),
        });
        const fullSnapshot: IAgentWorkspaceSnapshot = {
            ...createSnapshot(tabB),
            activeTabId: tabB.tabId,
            panes: [
                {
                    paneId: requirePaneId('pane-a'),
                    tabIds: [tabA.tabId, tabB.tabId],
                    activeTabId: tabB.tabId,
                },
            ],
            tabs: [tabA, tabB],
        };

        const projected = projectAssistantMcpWorkspaceSnapshot(fullSnapshot, binding);
        expect(projected.activeTabId).toBe('tab-a');
        expect(projected.summary.activeDocument?.tabId).toBe('tab-a');
        expect(projected.summary.documentCount).toBe(1);
        expect(projected.tabs.map((tab) => tab.tabId)).toEqual(['tab-a']);
        expect(projected.panes).toEqual([
            {
                paneId: requirePaneId('pane-a'),
                activeTabId: requireTabId('tab-a'),
                tabIds: [requireTabId('tab-a')],
            },
        ]);
        expect(projected.recentFiles).toEqual([]);
    });

    it('isolates concurrent active turn bindings behind per-session bearer tokens', () => {
        const bindingA: IAssistantSessionScopeBinding = {
            ...binding,
            sessionKey: 'codex:document:/tmp/a.pdf',
            turnGeneration: allocateAssistantTurnGeneration(),
        };
        const bindingB: IAssistantSessionScopeBinding = {
            ...binding,
            sessionKey: 'codex:document:/tmp/b.pdf',
            scopeKey: 'document:/tmp/b.pdf',
            tabId: requireTabId('tab-b'),
            turnGeneration: allocateAssistantTurnGeneration(),
        };
        expect(bindingB.turnGeneration).toBeGreaterThan(bindingA.turnGeneration);

        const tokenA = issueAssistantMcpToken(bindingA.sessionKey);
        const tokenB = issueAssistantMcpToken(bindingB.sessionKey);
        setActiveAssistantMcpSessionScope(bindingA);
        setActiveAssistantMcpSessionScope(bindingB);

        expect(resolveSessionKeyByMcpToken(tokenA)).toBe(bindingA.sessionKey);
        expect(resolveSessionKeyByMcpToken(tokenB)).toBe(bindingB.sessionKey);
        expect(getAssistantMcpSessionScope(bindingA.sessionKey)?.tabId).toBe('tab-a');
        expect(getAssistantMcpSessionScope(bindingB.sessionKey)?.tabId).toBe('tab-b');

        revokeAssistantMcpToken(tokenA);
        expect(resolveSessionKeyByMcpToken(tokenA)).toBeNull();
        expect(resolveSessionKeyByMcpToken(tokenB)).toBe(bindingB.sessionKey);
    });
});
