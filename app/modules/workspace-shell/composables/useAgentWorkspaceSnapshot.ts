import type {Ref} from 'vue';
import type {
    IAgentCommandCancelRequest,
    IAgentCommandExecutionScope,
    IAgentCommandRequest,
    IAgentCommandResponse,
    IAgentRendererAck,
    TAgentWorkspaceCommandTarget,
    IAgentWorkspaceSnapshot,
    IAgentWorkspaceSnapshotRequest,
    IAgentWorkspaceSnapshotResponse,
} from '@contracts/agent';
import type {IEditorPaneState, TEditorLayoutNode} from '@contracts/editorPanes';
import type {IDocumentRevisionInfo, TDocumentRevisionToken} from '@contracts/documentRevision';
import type {ITab} from '@app/types/tabs';
import type {IRecentFile} from '@contracts/shared';
import type {IWorkspaceAgentCommandContext} from '@app/types/workspaceExpose';
import {isEqual} from 'es-toolkit';
import {getAgentCapability} from '@app/utils/getAgentCapability';
import {guardAsync} from '@app/utils/asyncGuard';
import {BrowserLogger} from '@app/utils/browserLogger';
import {getErrorMessage} from '@app/utils/error';
import {buildAgentWorkspaceSnapshot} from '@app/modules/workspace-shell/agent/buildAgentWorkspaceSnapshot';
import {
    describeTabDocument,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {resolveDocumentRefBackend} from '@app/utils/documentRef';

interface IUseAgentWorkspaceSnapshotOptions {
    panes: Ref<IEditorPaneState[]>;
    tabs: Ref<ITab[]>;
    layout: Ref<TEditorLayoutNode | null>;
    activePaneId: Ref<string | null>;
    activeTabId: Ref<string | null>;
    recentFiles?: Ref<IRecentFile[]>;
    recentFilesResolved?: Ref<boolean>;
    documentSessionsByTabId: Ref<Record<string, IWorkspaceDocumentController>>;
    getPaneByTabId(tabId: string): IEditorPaneState | null;
    activateTab(paneId: string, tabId: string): void;
}

export const useAgentWorkspaceSnapshot = (options: IUseAgentWorkspaceSnapshotOptions) => {
    let unsubscribeWorkspaceSnapshotRequest: (() => void) | null = null;
    let unsubscribeCommandRequest: (() => void) | null = null;
    let unsubscribeCommandCancelRequest: (() => void) | null = null;
    let cachedSnapshotRevision = 0;
    let cachedSnapshotSignature = '';
    let cachedSnapshot: IAgentWorkspaceSnapshot | null = null;
    // Each running command, until main acknowledges its response. A scoped
    // one keeps the tab's turn from reconciling, and holds the revision the
    // command itself committed, if any.
    const activeCommands = shallowReactive(
        new Map<
            string,
            {
                abortController: AbortController;
                tabId: string | undefined;
                committedRevision?: TDocumentRevisionToken;
            }
        >(),
    );

    function createToolbarSnapshotSignature(tabId: string) {
        const snapshot = options.documentSessionsByTabId.value[tabId]?.getView(tabId)?.toolbarSnapshot.value;
        if (!snapshot) {
            return null;
        }

        return {
            hasPdf: snapshot.hasPdf,
            isDjvuMode: snapshot.isDjvuMode,
            hasOpenError: snapshot.hasOpenError,
            currentPage: snapshot.currentPage,
            totalPages: snapshot.totalPages,
        };
    }

    function createDocumentSessionSignature(tabId: string) {
        const session = options.documentSessionsByTabId.value[tabId];
        const snapshot = session?.snapshot.value ?? null;
        if (!snapshot) {
            return null;
        }

        return {
            sessionId: snapshot.sessionId,
            sessionRevision: snapshot.sessionRevision,
            phase: snapshot.phase,
            documentSessionKey: snapshot.identity.documentSessionKey,
            documentInstanceId: snapshot.identity.documentInstanceId,
            documentRef: snapshot.identity.documentRef,
            documentBackend: resolveDocumentRefBackend(snapshot.identity.documentRef),
            documentRevisionToken: snapshot.identity.revisionInfo?.token ?? null,
            transactionId: snapshot.activeTransaction?.id ?? null,
            transactionKind: snapshot.activeTransaction?.kind ?? null,
            mounted: Boolean(session?.getView(tabId)?.mountedWorkspace.value),
        };
    }

    function createSnapshotSignature() {
        return JSON.stringify({
            activePaneId: options.activePaneId.value,
            activeTabId: options.activeTabId.value,
            layout: options.layout.value,
            panes: options.panes.value.map((pane) => ({
                paneId: pane.paneId,
                activeTabId: pane.activeTabId,
                tabIds: pane.tabIds,
            })),
            tabs: options.tabs.value.map((tab) => ({
                id: tab.id,
                document: getTabSession(tab.id) ? describeTabDocument(getTabSession(tab.id)!.snapshot.value) : null,
                documentIdentity: getTabDocumentIdentity(tab.id),
                documentSession: createDocumentSessionSignature(tab.id),
                toolbar: createToolbarSnapshotSignature(tab.id),
            })),
            recentFiles: (options.recentFiles?.value ?? []).map((file) => ({
                originalPath: file.originalPath,
                backend: file.backend,
                fileName: file.fileName,
                timestamp: file.timestamp,
                fileSize: file.fileSize,
            })),
            recentFilesResolved: options.recentFilesResolved?.value ?? false,
        });
    }

    function getCachedSnapshot() {
        const signature = createSnapshotSignature();
        if (cachedSnapshot && signature === cachedSnapshotSignature) {
            return {
                revision: cachedSnapshotRevision,
                snapshot: cachedSnapshot,
            };
        }

        cachedSnapshotSignature = signature;
        cachedSnapshotRevision += 1;
        cachedSnapshot = buildAgentWorkspaceSnapshot(options);
        return {
            revision: cachedSnapshotRevision,
            snapshot: cachedSnapshot,
        };
    }

    function createSnapshotResponse(request: IAgentWorkspaceSnapshotRequest): IAgentWorkspaceSnapshotResponse {
        const cached = getCachedSnapshot();
        if (request.lastSeenRevision !== undefined && request.lastSeenRevision === cached.revision) {
            return {
                requestId: request.requestId,
                ...(request.windowId === undefined ? {} : {windowId: request.windowId}),
                ok: true,
                revision: cached.revision,
                unchanged: true,
            };
        }

        return {
            requestId: request.requestId,
            ...(request.windowId === undefined ? {} : {windowId: request.windowId}),
            ok: true,
            revision: cached.revision,
            snapshot: cached.snapshot,
        };
    }

    function createCommandErrorResponse(
        request: IAgentCommandRequest,
        error: unknown,
        successor?: IAgentCommandResponse['successor'],
    ): IAgentCommandResponse {
        return {
            requestId: request.requestId,
            ...(request.windowId === undefined ? {} : {windowId: request.windowId}),
            ok: false,
            error: getErrorMessage(error),
            ...(successor === undefined ? {} : {successor}),
        };
    }

    function logRejectedAck(kind: 'snapshot' | 'command', requestId: string, ack: IAgentRendererAck) {
        if (ack.accepted) {
            return;
        }
        BrowserLogger.warn('agent', 'Agent response was not accepted', {
            kind,
            requestId,
            reason: ack.reason ?? 'unknown-request',
        });
    }

    async function submitWorkspaceSnapshotWithAck(response: IAgentWorkspaceSnapshotResponse) {
        const ack = await getAgentCapability().submitWorkspaceSnapshot(response);
        logRejectedAck('snapshot', response.requestId, ack);
    }

    async function submitCommandResponseWithAck(response: IAgentCommandResponse) {
        const ack = await getAgentCapability().submitCommandResponse(response);
        logRejectedAck('command', response.requestId, ack);
    }

    // The command waits for this tab's own view; null means that view failed
    // or was removed, or the tab now shows another one, and the command ends
    // instead of using it. Mounting a cold view restores its document, so the
    // view, not the document's revision, is what activation is checked against.
    // Cancelling the command ends the wait for a view that may never mount.
    async function activateTabForAgent(tabId: string, signal: AbortSignal) {
        const pane = options.getPaneByTabId(tabId);
        if (!pane) {
            throw new Error(`Tab ${tabId} is not open.`);
        }

        const session = getTabSession(tabId);
        const view = session?.getView(tabId) ?? null;
        options.activateTab(pane.paneId, tabId);
        const workspace = await Promise.race([
            view?.whenMounted() ?? null,
            new Promise<never>((_resolve, reject) => {
                signal.addEventListener('abort', () => reject(createAgentCommandAbortError()), {once: true});
            }),
        ]);
        return {
            paneId: pane.paneId,
            workspace: getTabSession(tabId) === session && session?.getView(tabId) === view ? workspace : null,
        };
    }

    // Actions whose UI dialogs are presented by WorkspaceSaveDialogHost only
    // when the tab is both visible and the active tab (`visible && isActive`).
    const ACTIVE_DIALOG_SCOPED_ACTION_IDS = new Set(['export.images', 'export.multi_page_tiff', 'page_ops.convert_to_pdf', 'file.print']);

    // Actions whose implementation needs a visible rendered reader or user-facing UI.
    // A scoped assistant turn never steals tab focus for these: it runs directly if
    // the tab is already visible in any pane, or reports a recoverable visibility error.
    const VISUAL_SCOPED_ACTION_IDS = new Set([
        'document.capture_page_image',
        'document.screenshot_page',
        'ui.close_popups',
        'ocr.open_popup',
        'annotation.open_note',
        'annotation.focus',
        'annotation.create_note',
        'annotation.start_note_placement',
        'annotation.select_tool',
        'annotation.set_tool',
        'annotation.create_text_markup',
        'annotation.mark_text',
        'page_ops.insert_pages',
        'file.save_as',
        'file.print_current_page',
    ]);

    function isTabVisibleInAnyPane(tabId: string) {
        return options.panes.value.some((pane) => pane.activeTabId === tabId);
    }

    // A passive command reads only an already mounted view and never activates.
    function getMountedWorkspace(tabId: string) {
        return getTabSession(tabId)?.getView(tabId)?.mountedWorkspace.value ?? null;
    }

    function createAgentCommandAbortError() {
        const error = new Error('Agent command was aborted.');
        error.name = 'AbortError';
        return error;
    }

    function assertSignalActive(signal: AbortSignal) {
        if (signal.aborted) {
            throw createAgentCommandAbortError();
        }
    }

    function getTabDocumentIdentity(tabId: string): IDocumentRevisionInfo | null {
        return getTabSession(tabId)?.snapshot.value.identity.revisionInfo ?? null;
    }

    function getTabDocumentInstanceId(tabId: string) {
        return getTabSession(tabId)?.snapshot.value.identity.documentInstanceId ?? null;
    }

    function getTabDocumentRef(tabId: string) {
        return getTabSession(tabId)?.snapshot.value.identity.documentRef ?? null;
    }

    function getTabDocumentBackend(tabId: string) {
        return resolveDocumentRefBackend(getTabDocumentRef(tabId));
    }

    function getTabSession(tabId: string) {
        return options.documentSessionsByTabId.value[tabId] ?? null;
    }

    function getTabCommandTarget(tabId: string): TAgentWorkspaceCommandTarget | null {
        const session = getTabSession(tabId);
        return session?.getView(tabId) ? session.createCommandTarget(tabId) : null;
    }

    function documentIdentityMatches(expected: IDocumentRevisionInfo | null, actual: IDocumentRevisionInfo | null) {
        if (!expected) {
            return true;
        }

        return actual?.documentRef === expected.documentRef && actual.token === expected.token;
    }

    function assertScopeMatchesTab(scope: IAgentCommandExecutionScope | undefined, tabId: string, strictRevision = true) {
        if (!scope) {
            return;
        }
        if (scope.tabId !== tabId) {
            throw new Error(`Agent command target tab changed: expected ${scope.tabId}, got ${tabId}.`);
        }

        assertCommandTargetCurrent(scope.commandTarget, strictRevision);

        if ((scope.documentInstanceId ?? null) !== getTabDocumentInstanceId(tabId)) {
            throw new Error('Agent command target document changed.');
        }

        const actualIdentity = getTabDocumentIdentity(tabId);
        if (scope.documentIdentity) {
            const matches = strictRevision
                ? documentIdentityMatches(scope.documentIdentity, actualIdentity)
                : actualIdentity?.documentRef === scope.documentIdentity.documentRef;
            if (!matches) {
                throw new Error('Agent command target document changed.');
            }
            return;
        }

        if (scope.documentRef !== null && getTabDocumentRef(tabId) !== scope.documentRef) {
            throw new Error('Agent command target document changed.');
        }

        if (scope.documentBackend !== undefined && getTabDocumentBackend(tabId) !== scope.documentBackend) {
            throw new Error('Agent command target document changed.');
        }
    }

    function assertCommandTargetCurrent(target: TAgentWorkspaceCommandTarget | null | undefined, strictRevision = true) {
        if (!target) {
            return;
        }

        const session = getTabSession(target.tabId);
        if (!session) {
            throw new Error('stale-command-target');
        }

        if (strictRevision) {
            const validation = session.validateCommandTarget(target);
            if (!validation.ok) {
                throw new Error('stale-command-target');
            }
            return;
        }

        const snapshot = unref(session.snapshot);
        if (
            !session.getView(target.tabId) ||
            target.sessionId !== snapshot.sessionId ||
            target.documentRef !== snapshot.identity.documentRef ||
            (target.documentInstanceId ?? null) !== snapshot.identity.documentInstanceId ||
            (target.documentBackend !== undefined && target.documentBackend !== resolveDocumentRefBackend(snapshot.identity.documentRef))
        ) {
            throw new Error('stale-command-target');
        }
    }

    function assertCapturedIdentityMatches(tabId: string, expectedIdentity: IDocumentRevisionInfo | null, strictRevision = true) {
        if (!expectedIdentity) {
            return;
        }

        const actualIdentity = getTabDocumentIdentity(tabId);
        const matches = strictRevision
            ? documentIdentityMatches(expectedIdentity, actualIdentity)
            : actualIdentity?.documentRef === expectedIdentity.documentRef;
        if (!matches) {
            throw new Error('Agent command target document changed.');
        }
    }

    function resolveScopedTabId(request: IAgentCommandRequest, commandTabId: string | null | undefined, fallbackMessage: string) {
        if (request.scope && commandTabId && request.scope.tabId !== commandTabId) {
            throw new Error(`Agent command target tab changed: expected ${request.scope.tabId}, got ${commandTabId}.`);
        }
        const tabId = request.scope?.tabId ?? commandTabId ?? options.activeTabId.value;
        if (!tabId) {
            throw new Error(fallbackMessage);
        }
        return tabId;
    }

    function assertCommandCurrentDocument(
        request: IAgentCommandRequest,
        tabId: string,
        signal: AbortSignal,
        expectedIdentity: IDocumentRevisionInfo | null,
        strictRevision = true,
        expectedCommandTarget: TAgentWorkspaceCommandTarget | null = null,
    ) {
        assertSignalActive(signal);
        assertScopeMatchesTab(request.scope, tabId, strictRevision);
        assertCommandTargetCurrent(expectedCommandTarget, strictRevision);
        if (!request.scope && !expectedCommandTarget) {
            assertCapturedIdentityMatches(tabId, expectedIdentity, strictRevision);
        }
    }

    function createCommandContext(
        request: IAgentCommandRequest,
        tabId: string,
        signal: AbortSignal,
        expectedIdentity: IDocumentRevisionInfo | null,
        expectedCommandTarget: TAgentWorkspaceCommandTarget | null,
    ): IWorkspaceAgentCommandContext {
        const commandTarget = request.scope?.commandTarget ?? expectedCommandTarget;
        return {
            signal,
            documentIdentity: request.scope?.documentIdentity ?? expectedIdentity,
            documentInstanceId: request.scope?.documentInstanceId ?? getTabDocumentInstanceId(tabId),
            ...(commandTarget ? {commandTarget} : {}),
            recordDocumentCommit: (revision) => {
                const command = activeCommands.get(request.requestId);
                if (command) {
                    command.committedRevision = revision;
                }
            },
            assertCurrentDocument: (contextOptions = {}) => {
                assertCommandCurrentDocument(
                    request,
                    tabId,
                    signal,
                    expectedIdentity,
                    contextOptions.allowRevisionChange !== true,
                    expectedCommandTarget,
                );
            },
        };
    }

    async function runCommand(request: IAgentCommandRequest, signal: AbortSignal) {
        if (request.command.name === 'activate_tab') {
            const tabId = resolveScopedTabId(request, request.command.arguments.tabId, 'No active tab is available for activation.');
            const expectedIdentity = request.scope?.documentIdentity ?? getTabDocumentIdentity(tabId);
            const expectedCommandTarget = request.scope?.commandTarget ?? getTabCommandTarget(tabId);
            assertCommandCurrentDocument(request, tabId, signal, expectedIdentity, true, expectedCommandTarget);
            if (request.scope !== undefined) {
                if (!isTabVisibleInAnyPane(tabId)) {
                    throw new Error(`Activating tab ${tabId} requires it to be visible. Switch to this tab and retry.`);
                }
                const pane = options.getPaneByTabId(tabId);
                if (!pane) {
                    throw new Error(`Tab ${tabId} is not open.`);
                }
                const workspace = getMountedWorkspace(tabId);
                if (!workspace) {
                    throw new Error(`Workspace for tab ${tabId} is not available.`);
                }
                return {
                    activePaneId: pane.paneId,
                    activeTabId: tabId,
                };
            }
            const {paneId, workspace} = await activateTabForAgent(tabId, signal);
            assertSignalActive(signal);
            if (!workspace) {
                throw new Error(`Workspace for tab ${tabId} is not available.`);
            }
            return {
                activePaneId: paneId,
                activeTabId: tabId,
            };
        }

        if (request.command.name === 'read_resource') {
            const tabId = resolveScopedTabId(request, request.command.arguments.tabId, 'No active tab is available for resource reads.');

            const expectedIdentity = request.scope?.documentIdentity ?? getTabDocumentIdentity(tabId);
            const expectedCommandTarget = request.scope?.commandTarget ?? getTabCommandTarget(tabId);
            assertCommandCurrentDocument(request, tabId, signal, expectedIdentity, true, expectedCommandTarget);
            const workspace = getMountedWorkspace(tabId);
            if (!workspace) {
                throw new Error(
                    `Workspace for tab ${tabId} is not available without activating it. Activate the tab explicitly, then retry.`,
                );
            }

            const context = createCommandContext(request, tabId, signal, expectedIdentity, expectedCommandTarget);
            const result = await workspace.readAgentResource(request.command.arguments.uri, context);
            assertCommandCurrentDocument(request, tabId, signal, expectedIdentity, true, expectedCommandTarget);
            return {
                activePaneId: options.activePaneId.value,
                activeTabId: options.activeTabId.value,
                targetTabId: tabId,
                ...result,
            };
        }

        if (request.command.name === 'run_action') {
            const tabId = resolveScopedTabId(request, request.command.arguments.tabId, 'No active tab is available for agent actions.');

            const expectedIdentity = request.scope?.documentIdentity ?? getTabDocumentIdentity(tabId);
            const expectedCommandTarget = request.scope?.commandTarget ?? getTabCommandTarget(tabId);
            assertCommandCurrentDocument(request, tabId, signal, expectedIdentity, true, expectedCommandTarget);
            // The document handler validates input before its dry-run return.
            // Only these preview handlers execute passively without dryRun.
            const passive =
                request.command.arguments.dryRun === true ||
                request.command.arguments.id === 'ocr.status' ||
                request.command.arguments.id === 'bookmarks.preview_tree' ||
                request.command.arguments.id === 'page_labels.preview' ||
                request.command.arguments.id === 'toc.preview_tree' ||
                request.command.arguments.id === 'page_numbering.preview';
            const scoped = request.scope !== undefined;
            if (scoped && !passive) {
                const actionId = request.command.arguments.id;
                if (
                    ACTIVE_DIALOG_SCOPED_ACTION_IDS.has(actionId) &&
                    (options.activeTabId.value !== tabId || !isTabVisibleInAnyPane(tabId))
                ) {
                    throw new Error(
                        `Action "${actionId}" requires tab ${tabId} to be the active tab so its dialog can be presented. Switch to this tab and retry.`,
                    );
                }
                if (VISUAL_SCOPED_ACTION_IDS.has(actionId) && !isTabVisibleInAnyPane(tabId)) {
                    throw new Error(`Action "${actionId}" requires tab ${tabId} to be visible. Switch to this tab and retry.`);
                }
            }
            const workspace = passive || scoped ? getMountedWorkspace(tabId) : (await activateTabForAgent(tabId, signal)).workspace;
            assertCommandCurrentDocument(request, tabId, signal, expectedIdentity, true, expectedCommandTarget);
            if (!workspace) {
                throw new Error(
                    `Workspace for tab ${tabId} is not available without activating it. Activate the tab explicitly, then retry.`,
                );
            }

            const context = createCommandContext(request, tabId, signal, expectedIdentity, expectedCommandTarget);
            const result = await workspace.runAgentAction(
                request.command.arguments.id,
                request.command.arguments.input,
                request.command.arguments.dryRun === undefined ? {} : {dryRun: request.command.arguments.dryRun},
                context,
            );
            await nextTick();
            assertCommandCurrentDocument(request, tabId, signal, expectedIdentity, passive, expectedCommandTarget);
            return {
                ...result,
                activePaneId: options.activePaneId.value,
                activeTabId: options.activeTabId.value,
                targetTabId: tabId,
            };
        }

        const tabId = resolveScopedTabId(request, request.command.arguments.tabId, 'No active tab is available for page navigation.');

        const expectedIdentity = request.scope?.documentIdentity ?? getTabDocumentIdentity(tabId);
        const expectedCommandTarget = request.scope?.commandTarget ?? getTabCommandTarget(tabId);
        assertCommandCurrentDocument(request, tabId, signal, expectedIdentity, true, expectedCommandTarget);
        const scoped = request.scope !== undefined;
        let paneId: string;
        let workspace: ReturnType<typeof getMountedWorkspace>;
        if (scoped) {
            if (!isTabVisibleInAnyPane(tabId)) {
                throw new Error(`Navigating to a page requires tab ${tabId} to be visible. Switch to this tab and retry.`);
            }
            const pane = options.getPaneByTabId(tabId);
            if (!pane) {
                throw new Error(`Tab ${tabId} is not open.`);
            }
            paneId = pane.paneId;
            workspace = getMountedWorkspace(tabId);
        } else {
            const activated = await activateTabForAgent(tabId, signal);
            paneId = activated.paneId;
            workspace = activated.workspace;
        }
        assertCommandCurrentDocument(request, tabId, signal, expectedIdentity, true, expectedCommandTarget);
        if (!workspace) {
            throw new Error(`Workspace for tab ${tabId} is not available.`);
        }

        const ticket = workspace.handleGoToPage(request.command.arguments.page);
        if (ticket) {
            const outcome = await new Promise<Awaited<typeof ticket.finished>>((resolve, reject) => {
                if (signal.aborted) {
                    reject(new Error('Agent command was aborted.'));
                    return;
                }
                const onAbort = () => reject(new Error('Agent command was aborted.'));
                signal.addEventListener('abort', onAbort, {once: true});
                void ticket.finished.then(
                    (value) => {
                        signal.removeEventListener('abort', onAbort);
                        resolve(value);
                    },
                    (error: unknown) => {
                        signal.removeEventListener('abort', onAbort);
                        reject(error);
                    },
                );
            });
            if (outcome.kind !== 'arrived') {
                throw new Error(`Navigation to page ${request.command.arguments.page} did not complete (${outcome.kind}).`);
            }
        }
        await nextTick();
        assertCommandCurrentDocument(request, tabId, signal, expectedIdentity, true, expectedCommandTarget);
        const snapshot = workspace.getToolbarSnapshot();
        return {
            activePaneId: paneId,
            activeTabId: tabId,
            currentPage: snapshot.currentPage,
            totalPages: snapshot.totalPages,
        };
    }

    function submitSnapshot(request: IAgentWorkspaceSnapshotRequest) {
        let response: IAgentWorkspaceSnapshotResponse;
        try {
            response = createSnapshotResponse(request);
        } catch (error) {
            response = {
                requestId: request.requestId,
                ...(request.windowId === undefined ? {} : {windowId: request.windowId}),
                ok: false,
                error: getErrorMessage(error),
            };
        }

        guardAsync(submitWorkspaceSnapshotWithAck(response), {
            category: 'background-diagnostic',
            scope: 'agent',
            message: 'Failed to submit agent workspace snapshot',
        });
    }

    // A scoped command that committed a revision of its own document reports
    // it while it is still the current one, so the assistant turn that ran it
    // keeps working on it. A revision another view committed meanwhile is
    // not the command's and ends the turn's authority instead.
    function describeCommandSuccessor(
        scope: IAgentCommandExecutionScope | undefined,
        committedRevision: TDocumentRevisionToken | undefined,
    ) {
        const documentIdentity = scope?.commandTarget && committedRevision ? getTabDocumentIdentity(scope.tabId) : null;
        const commandTarget = documentIdentity?.token === committedRevision ? getTabCommandTarget(scope?.tabId ?? '') : null;
        if (!commandTarget || !documentIdentity || isEqual(commandTarget, scope?.commandTarget)) {
            return undefined;
        }
        // Plain copies: the session's reactive identity cannot cross IPC.
        return {
            commandTarget: {...commandTarget},
            documentIdentity: {...documentIdentity},
        };
    }

    function submitCommandResult(request: IAgentCommandRequest) {
        const abortController = new AbortController();
        activeCommands.set(request.requestId, {
            abortController,
            tabId: request.scope?.tabId,
        });
        guardAsync(
            runCommand(request, abortController.signal)
                .then((result) => {
                    const successor = describeCommandSuccessor(request.scope, activeCommands.get(request.requestId)?.committedRevision);
                    return submitCommandResponseWithAck({
                        requestId: request.requestId,
                        ...(request.windowId === undefined ? {} : {windowId: request.windowId}),
                        ok: true,
                        result,
                        ...(successor === undefined ? {} : {successor}),
                    });
                })
                .catch((error) => {
                    const successor = describeCommandSuccessor(request.scope, activeCommands.get(request.requestId)?.committedRevision);
                    return submitCommandResponseWithAck(createCommandErrorResponse(request, error, successor));
                })
                .finally(() => {
                    abortController.abort();
                    // Main has adopted any successor by the time it acknowledges.
                    activeCommands.delete(request.requestId);
                }),
            {
                category: 'background-diagnostic',
                scope: 'agent',
                message: 'Failed to submit agent command response',
            },
        );
    }

    function cancelCommandRequest(request: IAgentCommandCancelRequest) {
        activeCommands.get(request.requestId)?.abortController.abort(createAgentCommandAbortError());
    }

    onMounted(() => {
        guardAsync(
            (async () => {
                const agent = getAgentCapability();
                unsubscribeWorkspaceSnapshotRequest = agent.onWorkspaceSnapshotRequest(submitSnapshot);
                unsubscribeCommandRequest = agent.onCommandRequest(submitCommandResult);
                unsubscribeCommandCancelRequest = agent.onCommandCancelRequest(cancelCommandRequest);
            })(),
            {
                category: 'background-diagnostic',
                scope: 'agent',
                message: 'Failed to attach agent workspace bridge',
            },
        );
    });

    onUnmounted(() => {
        for (const command of activeCommands.values()) {
            command.abortController.abort();
        }
        activeCommands.clear();
        unsubscribeWorkspaceSnapshotRequest?.();
        unsubscribeWorkspaceSnapshotRequest = null;
        unsubscribeCommandRequest?.();
        unsubscribeCommandRequest = null;
        unsubscribeCommandCancelRequest?.();
        unsubscribeCommandCancelRequest = null;
    });

    return {
        buildSnapshot: () => buildAgentWorkspaceSnapshot(options),
    };
};
