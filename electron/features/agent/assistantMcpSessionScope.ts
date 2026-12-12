import { createHash, randomBytes } from 'node:crypto';
import type {
    IAgentCommandExecutionScope,
    IAgentCommandSuccessor,
    IAgentDocumentReference,
    IAgentTabSnapshot,
    IAgentWorkspaceSnapshot,
    TAgentAssistantProviderId,
    TAgentCommand,
    TAgentWorkspaceCommandTarget,
} from '@contracts/agent';
import type { TDocumentBackend, TDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo } from '@contracts/documentRevision';
import type { TDocumentInstanceId } from '@contracts/documentInstanceId';
import type { TTabId } from '@contracts/windowTabs';

/** The live document grant of one running assistant turn. */
export interface IAssistantSessionScopeBinding {
    sessionKey: string;
    scopeKey: string;
    provider: TAgentAssistantProviderId;
    turnGeneration: number;
    windowId: number;
    tabId: TTabId;
    documentSessionKey?: string | null;
    documentRef: TDocumentRef | null;
    documentBackend?: TDocumentBackend;
    documentInstanceId?: TDocumentInstanceId | null;
    documentIdentity: IDocumentRevisionInfo | null;
    commandTarget?: TAgentWorkspaceCommandTarget;
}

const activeBindingsBySessionKey = new Map<string, IAssistantSessionScopeBinding>();
const sessionKeyByTokenHash = new Map<string, string>();
let lastRegisteredSessionKey: string | null = null;
let nextTurnGeneration = 1;

function hashMcpToken(token: string) {
    return createHash('sha256').update(token, 'utf8').digest('hex');
}

export function allocateAssistantTurnGeneration() {
    return nextTurnGeneration++;
}

export function issueAssistantMcpToken(sessionKey: string) {
    const token = randomBytes(32).toString('hex');
    sessionKeyByTokenHash.set(hashMcpToken(token), sessionKey);
    return token;
}

export function revokeAssistantMcpToken(token: string | null | undefined) {
    if (!token) {
        return;
    }
    sessionKeyByTokenHash.delete(hashMcpToken(token));
}

export function revokeAssistantMcpTokensForSession(sessionKey: string) {
    for (const [tokenHash, ownerSessionKey] of sessionKeyByTokenHash) {
        if (ownerSessionKey === sessionKey) {
            sessionKeyByTokenHash.delete(tokenHash);
        }
    }
}

export function resolveSessionKeyByMcpToken(token: string) {
    return sessionKeyByTokenHash.get(hashMcpToken(token)) ?? null;
}

function cloneAssistantSessionScopeBinding(binding: IAssistantSessionScopeBinding): IAssistantSessionScopeBinding {
    return {
        ...binding,
        ...(binding.documentIdentity === null ? {} : { documentIdentity: { ...binding.documentIdentity } }),
        ...(binding.commandTarget === undefined ? {} : { commandTarget: { ...binding.commandTarget } }),
    };
}

export function getAssistantMcpSessionScope(sessionKey: string) {
    const binding = activeBindingsBySessionKey.get(sessionKey);
    return binding ? cloneAssistantSessionScopeBinding(binding) : null;
}

export function getActiveAssistantMcpSessionScope() {
    if (lastRegisteredSessionKey !== null) {
        const latest = activeBindingsBySessionKey.get(lastRegisteredSessionKey);
        if (latest) {
            return cloneAssistantSessionScopeBinding(latest);
        }
    }
    if (activeBindingsBySessionKey.size === 1) {
        const only = activeBindingsBySessionKey.values().next().value;
        return only ? cloneAssistantSessionScopeBinding(only) : null;
    }
    return null;
}

export function setActiveAssistantMcpSessionScope(binding: IAssistantSessionScopeBinding) {
    const cloned = cloneAssistantSessionScopeBinding(binding);
    activeBindingsBySessionKey.set(cloned.sessionKey, cloned);
    lastRegisteredSessionKey = cloned.sessionKey;
}

export function clearAssistantMcpSessionScope(sessionKey?: string) {
    if (sessionKey === undefined) {
        activeBindingsBySessionKey.clear();
        sessionKeyByTokenHash.clear();
        lastRegisteredSessionKey = null;
        return;
    }
    activeBindingsBySessionKey.delete(sessionKey);
    if (lastRegisteredSessionKey === sessionKey) {
        lastRegisteredSessionKey = activeBindingsBySessionKey.size === 1 ? (activeBindingsBySessionKey.keys().next().value ?? null) : null;
    }
}

type TAssistantTurnSuccessorListener = (binding: IAssistantSessionScopeBinding, successor: IAgentCommandSuccessor) => boolean;
let turnSuccessorListener: TAssistantTurnSuccessorListener | null = null;

/** The session owner adopts a successor its turn's own command committed. */
export function setAssistantTurnSuccessorListener(listener: TAssistantTurnSuccessorListener | null) {
    turnSuccessorListener = listener;
}

export function adoptAssistantTurnSuccessor(binding: IAssistantSessionScopeBinding, successor: IAgentCommandSuccessor) {
    return turnSuccessorListener?.(binding, successor) === true;
}

export function resolveAssistantMcpSessionScope(explicitWindowId?: number, sessionKey?: string) {
    const binding = sessionKey === undefined ? getActiveAssistantMcpSessionScope() : getAssistantMcpSessionScope(sessionKey);
    if (!binding) {
        throw new Error('No active assistant turn is bound to the internal EVB MCP session.');
    }
    if (explicitWindowId !== undefined && explicitWindowId !== binding.windowId) {
        throw new Error('Internal EVB MCP request targeted a different window than the active assistant turn.');
    }
    return binding;
}

function getSnapshotBindingTab(snapshot: IAgentWorkspaceSnapshot, binding: IAssistantSessionScopeBinding): IAgentTabSnapshot {
    const tab = snapshot.tabs.find((candidate) => candidate.tabId === binding.tabId);
    if (!tab) {
        throw new Error('The active assistant document tab is no longer open.');
    }
    return tab;
}

export function assertAssistantMcpSnapshotMatchesScope(snapshot: IAgentWorkspaceSnapshot, binding: IAssistantSessionScopeBinding) {
    const tab = getSnapshotBindingTab(snapshot, binding);
    assertAssistantMcpTabMatchesBinding(tab, binding);
}

function isProjectedDocumentTab(tab: IAgentTabSnapshot) {
    return tab.kind !== 'empty' && (Boolean(tab.fileName) || Boolean(tab.originalPath) || tab.hasPdf === true || tab.isDjvu === true);
}

function toProjectedDocumentReference(tab: IAgentTabSnapshot): IAgentDocumentReference {
    return {
        tabId: tab.tabId,
        paneId: tab.paneId,
        fileName: tab.fileName,
        originalPath: tab.originalPath,
        ...(tab.originalBackend === undefined ? {} : { originalBackend: tab.originalBackend }),
        ...(tab.documentSessionKey === undefined ? {} : { documentSessionKey: tab.documentSessionKey }),
        ...(tab.documentInstanceId === undefined ? {} : { documentInstanceId: tab.documentInstanceId }),
        ...(tab.documentIdentity === undefined ? {} : { documentIdentity: tab.documentIdentity }),
        ...(tab.commandTarget === undefined ? {} : { commandTarget: tab.commandTarget }),
        kind: tab.kind,
    };
}

/**
 * Projects a window workspace snapshot down to the single tab bound to an
 * embedded assistant turn so switching tabs in the UI never exposes another
 * tab as the assistant's active document.
 */
export function projectAssistantMcpWorkspaceSnapshot(
    snapshot: IAgentWorkspaceSnapshot,
    binding: IAssistantSessionScopeBinding,
): IAgentWorkspaceSnapshot {
    const tab = getSnapshotBindingTab(snapshot, binding);
    assertAssistantMcpTabMatchesBinding(tab, binding);
    const hasDocument = isProjectedDocumentTab(tab);
    const pane = tab.paneId ? snapshot.panes.find((candidate) => candidate.paneId === tab.paneId) : undefined;
    return {
        capturedAt: snapshot.capturedAt,
        activePaneId: pane?.paneId ?? tab.paneId ?? null,
        activeTabId: tab.tabId,
        summary: {
            mode: hasDocument ? 'open-document' : 'empty-workspace',
            activeDocument: hasDocument ? toProjectedDocumentReference(tab) : null,
            documentCount: hasDocument ? 1 : 0,
            recentFileCount: 0,
            recentFilesResolved: true,
        },
        panes: pane
            ? [
                  {
                      paneId: pane.paneId,
                      activeTabId: tab.tabId,
                      tabIds: [tab.tabId],
                  },
              ]
            : [],
        tabs: [tab],
        recentFiles: [],
        layout: null,
    };
}

export function assertAssistantMcpCommandMatchesBinding(command: TAgentCommand, binding: IAssistantSessionScopeBinding) {
    const targetTabId = command.arguments.tabId;
    if (targetTabId !== undefined && targetTabId !== binding.tabId) {
        throw new Error('Internal EVB MCP request targeted a different tab than the active assistant turn.');
    }
}

export function normalizeAssistantMcpCommandResult(
    result: Record<string, unknown>,
    binding: IAssistantSessionScopeBinding,
): Record<string, unknown> {
    if (!('activeTabId' in result) && !('activePaneId' in result)) {
        return result;
    }
    return {
        ...result,
        ...('activeTabId' in result ? { activeTabId: binding.tabId } : {}),
        ...('targetTabId' in result ? { targetTabId: binding.tabId } : {}),
    };
}

export function assertAssistantMcpTabMatchesBinding(
    tab: IAgentTabSnapshot,
    binding: IAssistantSessionScopeBinding,
    options: { tabIdAlreadyResolved?: boolean } = {},
) {
    if (options.tabIdAlreadyResolved !== true && tab.tabId !== binding.tabId) {
        throw new Error('Internal EVB MCP request targeted a different tab than the active assistant turn.');
    }
    if (binding.commandTarget && !commandTargetsMatch(binding.commandTarget, tab.commandTarget)) {
        throw new Error('The active assistant document changed before the internal EVB MCP request completed.');
    }
    if ((binding.documentInstanceId ?? null) !== (tab.documentInstanceId ?? null)) {
        throw new Error('The active assistant document changed before the internal EVB MCP request completed.');
    }
    if (binding.documentIdentity === null) {
        return;
    }
    if (
        tab.documentIdentity?.token !== binding.documentIdentity.token ||
        tab.documentIdentity.documentRef !== binding.documentIdentity.documentRef
    ) {
        throw new Error('The active assistant document changed before the internal EVB MCP request completed.');
    }
}

export function createAssistantCommandExecutionScope(binding: IAssistantSessionScopeBinding): IAgentCommandExecutionScope {
    return {
        windowId: binding.windowId,
        tabId: binding.tabId,
        documentRef: binding.documentRef,
        ...(binding.documentBackend === undefined ? {} : { documentBackend: binding.documentBackend }),
        documentInstanceId: binding.documentInstanceId ?? null,
        documentIdentity: binding.documentIdentity,
        ...(binding.commandTarget === undefined ? {} : { commandTarget: { ...binding.commandTarget } }),
    };
}

function commandTargetsMatch(expected: TAgentWorkspaceCommandTarget, actual: TAgentWorkspaceCommandTarget | undefined) {
    if (!actual) {
        return false;
    }

    if (
        expected.kind !== actual.kind ||
        expected.tabId !== actual.tabId ||
        expected.sessionId !== actual.sessionId ||
        expected.documentRef !== actual.documentRef ||
        expected.documentBackend !== actual.documentBackend ||
        (expected.documentInstanceId ?? null) !== (actual.documentInstanceId ?? null) ||
        expected.documentRevisionToken !== actual.documentRevisionToken
    ) {
        return false;
    }

    return expected.kind === 'transaction'
        ? actual.kind === 'transaction' && expected.transactionId === actual.transactionId
        : actual.kind === 'revision' && expected.sessionRevision === actual.sessionRevision;
}
