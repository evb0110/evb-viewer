import { usePageOperations } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePageOperations';
import { createAgentOptions } from '@tests/unit/app/modules/workspace-shell/agent/createAgentOptions';
import { createDocumentWorkspaceAgent } from '@app/modules/workspace-shell/agent/useDocumentWorkspaceAgent';
// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePaneId } from '@contracts/editorPanes';
import type { IEditorPaneState } from '@contracts/editorPanes';
import { requireEpochMs } from '@contracts/timestamps';
import { requireRequestId } from '@contracts/shared';
import { requireTabId } from '@contracts/windowTabs';
import { createApp, ref, shallowRef } from 'vue';
import type {
    IAgentCommandCancelRequest,
    IAgentCommandRequest,
    IAgentCommandResponse,
    IAgentWorkspaceSnapshotRequest,
} from '@contracts/agent';
import type { IDocumentRevisionInfo } from '@contracts/documentRevision';
import type { IAgentCapability } from '@contracts/agentPlatformFeature';
import type { IElectronAPI } from '@contracts/electronApi';
import { buildAgentWorkspaceSnapshot } from '@app/modules/workspace-shell/agent/buildAgentWorkspaceSnapshot';
import { useAgentWorkspaceSnapshot } from '@app/modules/workspace-shell/composables/useAgentWorkspaceSnapshot';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createDefaultWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import type { IWorkspaceExpose } from '@app/types/workspaceExpose';
import type { ITab } from '@app/types/tabs';
import type { IRecentFile } from '@contracts/shared';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { createWorkspaceExposeFixture } from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';

interface IWindowWithElectronApi extends Window {
    electronAPI?: IElectronAPI;
}
type TAgentHarnessCapability = Pick<
    IAgentCapability,
    'onCommandCancelRequest' | 'onCommandRequest' | 'onWorkspaceSnapshotRequest' | 'submitCommandResponse' | 'submitWorkspaceSnapshot'
>;

const initialElectronApi = (window as IWindowWithElectronApi).electronAPI;

function createWorkspace(
    overrides: Partial<ReturnType<IWorkspaceExpose['getToolbarSnapshot']>>,
    workspaceOverrides: Partial<IWorkspaceExpose> = {},
) {
    return createWorkspaceExposeFixture({
        getToolbarSnapshot: () => ({
            ...createDefaultWorkspaceToolbarSnapshot(),
            ...overrides,
        }),
        handleGoToPage: vi.fn(),
        readAgentResource: vi.fn(async () => ({ ok: true })),
        runAgentAction: vi.fn(async () => ({ ok: true })),
        ...workspaceOverrides,
    });
}

function createDocumentIdentity(token = 'revision-1', contentRevision = 1, documentRef = '/tmp/document.pdf'): IDocumentRevisionInfo {
    return {
        version: 1,
        token: requireDocumentRevisionToken(token),
        documentRef: requireDocumentRef(documentRef),
        authority: 'browser-document-store',
        contentRevision,
        mintedAt: requireEpochMs(contentRevision),
    };
}

function createPane(id: string, tabIds: string[], activeTabId: string | null): IEditorPaneState {
    return {
        paneId: requirePaneId(id),
        tabIds: tabIds.map((tabId) => requireTabId(tabId)),
        activeTabId: activeTabId === null ? null : requireTabId(activeTabId),
    };
}

// A tab controller holding the document a mounted workspace reported.
function createDocumentSession(
    tabId: string,
    options: {
        path: string;
        identity?: IDocumentRevisionInfo | null;
        isDjvu?: boolean;
        workspace?: IWorkspaceExpose | null;
    },
) {
    const session = createWorkspaceDocumentController({ tabId });
    session.commitFile({
        originalPath: requireDocumentRef(options.path),
        isDjvu: options.isDjvu ?? false,
        revisionInfo: options.identity === undefined ? createDocumentIdentity('revision-1', 1, options.path) : options.identity,
    });
    session.getView(tabId)?.publishToolbarSnapshot({
        ...createDefaultWorkspaceToolbarSnapshot(),
        hasPdf: true,
        currentPage: 1,
        totalPages: 3,
    });
    if (options.workspace) {
        session.attachWorkspace(tabId, options.workspace);
    }
    return session;
}

function recommitIdentity(session: IWorkspaceDocumentController, path: string, identity: IDocumentRevisionInfo) {
    session.commitFile({
        originalPath: requireDocumentRef(path),
        isDjvu: false,
        revisionInfo: identity,
    });
}

function createElectronApiFixture(agent: Partial<TAgentHarnessCapability>) {
    return createElectronPlatformApiFixture({ agent });
}

async function flushAsyncWork() {
    for (let index = 0; index < 5; index += 1) {
        await Promise.resolve();
    }
}

async function waitForAssertion(assertion: () => void) {
    let lastError: unknown;
    for (let attempt = 0; attempt < 20; attempt += 1) {
        try {
            assertion();
            return;
        } catch (error) {
            lastError = error;
            await Promise.resolve();
        }
    }
    throw lastError;
}

async function mountAgentWorkspaceSnapshotHarness(
    options: {
        activateTab?: () => void;
        agent?: TAgentHarnessCapability;
        getPaneByTabId?: (tabId: string) => IEditorPaneState | null;
        detachedWorkspace?: boolean;
        workspace?: IWorkspaceExpose;
        linkedWorkspace?: IWorkspaceExpose;
    } = {},
) {
    const panes = ref<IEditorPaneState[]>([createPane('pane-1', ['tab-1'], 'tab-1')]);
    const tabs = ref<ITab[]>([{ id: 'tab-1' }]);
    const activePaneId = ref('pane-1');
    const activeTabId = ref('tab-1');
    const workspace =
        options.workspace ??
        createWorkspace({
            hasPdf: true,
            currentPage: 1,
            totalPages: 3,
        });
    const firstIdentity = createDocumentIdentity('revision-1', 1);
    const session = createDocumentSession('tab-1', {
        path: '/tmp/document.pdf',
        identity: firstIdentity,
        workspace: options.detachedWorkspace ? null : workspace,
    });
    const documentSessionsByTabId = shallowRef<Record<string, IWorkspaceDocumentController>>({ 'tab-1': session });
    if (options.linkedWorkspace) {
        session.addView('tab-2');
        session.attachWorkspace('tab-2', options.linkedWorkspace);
        tabs.value.push({ id: 'tab-2' });
        panes.value.push(createPane('pane-2', ['tab-2'], 'tab-2'));
        documentSessionsByTabId.value = {
            'tab-1': session,
            'tab-2': session,
        };
    }
    const commandCancelCallbacks: Array<(request: IAgentCommandCancelRequest) => void> = [];
    const commandCallbacks: Array<(request: IAgentCommandRequest) => void> = [];
    const snapshotCallbacks: Array<(request: IAgentWorkspaceSnapshotRequest) => void> = [];
    const commandResponses: IAgentCommandResponse[] = [];
    const responseWaiters = new Map<string, (response: IAgentCommandResponse) => void>();
    const agent =
        options.agent ??
        ({
            onWorkspaceSnapshotRequest: vi.fn((callback) => {
                snapshotCallbacks.push(callback);
                return vi.fn();
            }),
            submitWorkspaceSnapshot: vi.fn<IAgentCapability['submitWorkspaceSnapshot']>(async (_response) => ({ accepted: true })),
            onCommandRequest: vi.fn((callback) => {
                commandCallbacks.push(callback);
                return vi.fn();
            }),
            onCommandCancelRequest: vi.fn((callback) => {
                commandCancelCallbacks.push(callback);
                return vi.fn();
            }),
            submitCommandResponse: vi.fn(async (response) => {
                commandResponses.push(response);
                responseWaiters.get(response.requestId)?.(response);
                responseWaiters.delete(response.requestId);
                return { accepted: true };
            }),
        } satisfies TAgentHarnessCapability);
    (window as IWindowWithElectronApi).electronAPI = createElectronApiFixture(agent);

    const app = createApp({
        setup() {
            useAgentWorkspaceSnapshot({
                panes,
                tabs,
                layout: ref(null),
                activePaneId,
                activeTabId,
                documentSessionsByTabId,
                getPaneByTabId:
                    options.getPaneByTabId ??
                    ((tabId) => panes.value.find((pane) => pane.tabIds.some((candidate) => candidate === tabId)) ?? null),
                activateTab: (paneId, tabId) => {
                    activePaneId.value = paneId;
                    activeTabId.value = tabId;
                    options.activateTab?.();
                },
            });
            return () => null;
        },
    });
    const host = document.createElement('div');
    document.body.append(host);
    app.mount(host);
    await flushAsyncWork();

    return {
        agent,
        app,
        panes,
        activePaneId,
        activeTabId,
        commandResponses,
        firstIdentity,
        session,
        async submitCommand(request: IAgentCommandRequest) {
            const result = new Promise<IAgentCommandResponse>((resolve) => responseWaiters.set(request.requestId, resolve));
            commandCallbacks[0]?.(request);
            return result;
        },
        submitCommandCancel(request: IAgentCommandCancelRequest) {
            commandCancelCallbacks[0]?.(request);
        },
        async submitSnapshot(request: IAgentWorkspaceSnapshotRequest) {
            for (const callback of snapshotCallbacks) {
                callback(request);
            }
            await flushAsyncWork();
        },
        workspace,
    };
}

afterEach(() => {
    const windowWithElectronApi = window as IWindowWithElectronApi;
    if (initialElectronApi === undefined) {
        delete windowWithElectronApi.electronAPI;
    } else {
        windowWithElectronApi.electronAPI = initialElectronApi;
    }
    document.body.innerHTML = '';
    vi.restoreAllMocks();
});

describe('buildAgentWorkspaceSnapshot', () => {
    it('distinguishes an empty attached tab from an open document and exposes recent files as metadata', () => {
        const panes = ref<IEditorPaneState[]>([createPane('pane-start', ['tab-empty'], 'tab-empty')]);
        const tabs = ref<ITab[]>([{ id: 'tab-empty' }]);
        const emptySession = createWorkspaceDocumentController({ tabId: 'tab-empty' });
        emptySession.attachWorkspace('tab-empty', createWorkspace({}));
        const recentFiles = ref<IRecentFile[]>([
            {
                fileName: 'Recent.djvu',
                originalPath: requireDocumentRef('/tmp/Recent.djvu'),
                timestamp: requireEpochMs(Date.UTC(2026, 5, 1)),
                fileSize: 1234,
            },
        ]);

        const snapshot = buildAgentWorkspaceSnapshot({
            panes,
            tabs,
            layout: ref(null),
            activePaneId: ref('pane-start'),
            activeTabId: ref('tab-empty'),
            recentFiles,
            recentFilesResolved: ref(true),
            documentSessionsByTabId: shallowRef({ 'tab-empty': emptySession }),
            getPaneByTabId: (tabId) => panes.value.find((pane) => pane.tabIds.some((candidate) => candidate === tabId)) ?? null,
        });

        expect(snapshot.summary).toEqual({
            mode: 'empty-workspace',
            activeDocument: null,
            documentCount: 0,
            recentFileCount: 1,
            recentFilesResolved: true,
        });
        expect(snapshot.tabs).toEqual([
            expect.objectContaining({
                tabId: 'tab-empty',
                kind: 'empty',
                workspaceAttached: true,
                readiness: expect.objectContaining({ status: 'empty' }),
            }),
        ]);
        expect(snapshot.recentFiles).toEqual([
            {
                fileName: 'Recent.djvu',
                originalPath: '/tmp/Recent.djvu',
                kind: 'djvu',
                openedAt: '2026-06-01T00:00:00.000Z',
                fileSize: 1234,
            },
        ]);
    });
});

describe('useAgentWorkspaceSnapshot bridge registration', () => {
    it('answers the first desktop snapshot request with a structured-cloneable workspace snapshot', async () => {
        const harness = await mountAgentWorkspaceSnapshotHarness();
        const cloneFailures: unknown[] = [];
        vi.mocked(harness.agent.submitWorkspaceSnapshot).mockImplementationOnce(async (response) => {
            try {
                structuredClone(response);
            } catch (error) {
                cloneFailures.push(error);
            }
            return { accepted: true };
        });

        await harness.submitSnapshot({
            requestId: requireRequestId('structured-cloneable-snapshot'),
            windowId: 42,
        });

        expect(cloneFailures).toEqual([]);
        expect(harness.agent.submitWorkspaceSnapshot).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                requestId: 'structured-cloneable-snapshot',
                windowId: 42,
                ok: true,
                snapshot: expect.objectContaining({ activeTabId: 'tab-1' }),
            }),
        );

        harness.app.unmount();
    });

    it('submits an explicit snapshot error response when snapshot creation fails', async () => {
        const explodeWhenResolvingPane = () => {
            throw new Error('snapshot exploded');
        };
        const harness = await mountAgentWorkspaceSnapshotHarness({ getPaneByTabId: explodeWhenResolvingPane });

        await harness.submitSnapshot({
            requestId: requireRequestId('snapshot-error'),
            windowId: 42,
        });

        expect(harness.agent.submitWorkspaceSnapshot).toHaveBeenCalledWith({
            requestId: 'snapshot-error',
            windowId: 42,
            ok: false,
            error: 'snapshot exploded',
        });

        harness.app.unmount();
    });
});

describe('useAgentWorkspaceSnapshot command guards', () => {
    it('aborts an in-flight command when main requests cancellation', async () => {
        let observedSignal: AbortSignal | null = null;
        const runAgentActionImpl: IWorkspaceExpose['runAgentAction'] = async (_id, _input, _options, context) =>
            new Promise<Record<string, unknown>>((_resolve, reject) => {
                observedSignal = context?.signal ?? null;
                context?.signal.addEventListener(
                    'abort',
                    () => {
                        reject(context.signal.reason ?? new Error('Agent command was aborted.'));
                    },
                    { once: true },
                );
            });
        const runAgentAction = vi.fn(runAgentActionImpl);
        const workspace = createWorkspace(
            {
                hasPdf: true,
                currentPage: 1,
                totalPages: 3,
            },
            { runAgentAction },
        );
        const harness = await mountAgentWorkspaceSnapshotHarness({ workspace });

        const responsePromise = harness.submitCommand({
            requestId: requireRequestId('command-cancelled'),
            command: {
                name: 'run_action',
                arguments: {
                    id: 'document.save',
                    tabId: requireTabId('tab-1'),
                },
            },
        });
        await waitForAssertion(() => {
            expect(workspace.runAgentAction).toHaveBeenCalledTimes(1);
        });

        harness.submitCommandCancel({ requestId: requireRequestId('command-cancelled') });

        await expect(responsePromise).resolves.toMatchObject({
            ok: false,
            error: 'Agent command was aborted.',
        });
        const signal = observedSignal as AbortSignal | null;
        expect(signal).not.toBeNull();
        expect(signal?.aborted).toBe(true);
        harness.app.unmount();
    });

    it.each([
        {
            recordOwnCommit: false,
            scenario: 'without a save receipt',
        },
        {
            recordOwnCommit: true,
            scenario: 'after its own save receipt is superseded',
        },
    ])('does not adopt a linked-view revision while file.save settles $scenario', async ({ recordOwnCommit }) => {
        const entered = Promise.withResolvers<undefined>();
        const finish = Promise.withResolvers<undefined>();
        const sessionRef: { current?: IWorkspaceDocumentController } = {};
        const runAgentAction: IWorkspaceExpose['runAgentAction'] = async (_id, _input, _options, context) => {
            if (recordOwnCommit) {
                const identity = createDocumentIdentity('revision-2', 2);
                recommitIdentity(sessionRef.current!, '/tmp/document.pdf', identity);
                context?.recordDocumentCommit?.(identity.token);
            }
            entered.resolve(undefined);
            await finish.promise;
            return { saved: true };
        };
        const linkedWorkspace = createWorkspace(
            { hasPdf: true },
            {
                runAgentAction: async () => {
                    recommitIdentity(sessionRef.current!, '/tmp/document.pdf', createDocumentIdentity('reader-revision', 3));
                    return { saved: true };
                },
            },
        );
        const harness = await mountAgentWorkspaceSnapshotHarness({
            workspace: createWorkspace({ hasPdf: true }, { runAgentAction }),
            linkedWorkspace,
        });
        const session = harness.session;
        sessionRef.current = session;
        const tabId = requireTabId('tab-1');
        const before = session.createCommandTarget(tabId);
        try {
            const responsePromise = harness.submitCommand({
                requestId: requireRequestId(`linked-reader-during-save-${recordOwnCommit}`),
                command: {
                    name: 'run_action',
                    arguments: {
                        id: 'file.save',
                        tabId,
                    },
                },
                scope: {
                    windowId: 1,
                    tabId,
                    commandTarget: before,
                    documentRef: before.documentRef,
                    documentIdentity: harness.firstIdentity,
                    documentInstanceId: before.documentInstanceId ?? null,
                },
            });
            await entered.promise;
            const savedTarget = recordOwnCommit ? session.createCommandTarget(tabId) : null;
            await linkedWorkspace.runAgentAction('file.save', {});
            finish.resolve(undefined);
            const response = await responsePromise;
            expect(response).toMatchObject({
                ok: true,
                result: { saved: true },
            });
            expect(session.snapshot.value.identity.revisionInfo?.token).toBe('reader-revision');
            expect(session.validateCommandTarget(before).ok).toBe(false);
            if (savedTarget) {
                expect(session.validateCommandTarget(savedTarget).ok).toBe(false);
            }
            expect(response.successor).toBeUndefined();
        } finally {
            finish.resolve(undefined);
            harness.app.unmount();
        }
    });

    it('rejects a command when a same-revision reopen changes only the document instance', async () => {
        const harnessRef: { current?: Awaited<ReturnType<typeof mountAgentWorkspaceSnapshotHarness>> } = {};
        const harness = await mountAgentWorkspaceSnapshotHarness({
            activateTab: () => {
                // Reopening the same file is a new document instance.
                const session = harnessRef.current!.session;
                void session.runOpen(
                    {
                        kind: 'open',
                        target: { originalPath: requireDocumentRef('/tmp/document.pdf') },
                    },
                    async () => ({ presentation: null }),
                );
            },
        });
        harnessRef.current = harness;

        const response = await harness.submitCommand({
            requestId: requireRequestId('command-session-instance-change'),
            command: {
                name: 'go_to_page',
                arguments: {
                    tabId: requireTabId('tab-1'),
                    page: 2,
                },
            },
        });

        expect(response).toMatchObject({
            ok: false,
            error: 'stale-command-target',
        });
        expect(harness.workspace.handleGoToPage).not.toHaveBeenCalled();
        harness.app.unmount();
    });

    it('rejects a command when the session target changes after activation', async () => {
        const harnessRef: { current?: Awaited<ReturnType<typeof mountAgentWorkspaceSnapshotHarness>> } = {};
        const harness = await mountAgentWorkspaceSnapshotHarness({
            activateTab: () => {
                recommitIdentity(
                    harnessRef.current!.session,
                    '/tmp/replacement.pdf',
                    createDocumentIdentity('revision-1', 1, '/tmp/replacement.pdf'),
                );
            },
        });
        harnessRef.current = harness;

        const response = await harness.submitCommand({
            requestId: requireRequestId('command-session-activation-change'),
            command: {
                name: 'go_to_page',
                arguments: {
                    tabId: requireTabId('tab-1'),
                    page: 2,
                },
            },
        });

        expect(response).toMatchObject({
            ok: false,
            error: 'stale-command-target',
        });
        expect(harness.workspace.handleGoToPage).not.toHaveBeenCalled();
        harness.app.unmount();
    });

    it('fails a command whose tab is removed before its view mounts, without using another view', async () => {
        const workspace = createWorkspace({ hasPdf: true });
        const h = await mountAgentWorkspaceSnapshotHarness({ linkedWorkspace: workspace });
        h.session.detachWorkspace('tab-2', workspace);
        try {
            const pendingResponse = h.submitCommand({
                requestId: requireRequestId('removed-navigation'),
                command: {
                    name: 'go_to_page',
                    arguments: {
                        tabId: requireTabId('tab-2'),
                        page: 2,
                    },
                },
            });
            await flushAsyncWork();
            h.session.removeView('tab-2');

            await expect(pendingResponse).resolves.toMatchObject({ ok: false });
            expect(workspace.handleGoToPage).not.toHaveBeenCalled();
            expect(h.workspace.handleGoToPage).not.toHaveBeenCalled();
        } finally {
            h.app.unmount();
        }
    });

    it("runs a cold tab's command in that tab's view once it has mounted", async () => {
        const workspace = createWorkspace({
            hasPdf: true,
            currentPage: 2,
            totalPages: 3,
        });
        const h = await mountAgentWorkspaceSnapshotHarness({ linkedWorkspace: workspace });
        h.session.detachWorkspace('tab-2', workspace);
        try {
            const pendingResponse = h.submitCommand({
                requestId: requireRequestId('cold-navigation'),
                command: {
                    name: 'go_to_page',
                    arguments: {
                        tabId: requireTabId('tab-2'),
                        page: 2,
                    },
                },
            });
            await flushAsyncWork();
            expect(h.commandResponses).toEqual([]);
            h.session.attachWorkspace('tab-2', workspace);

            await expect(pendingResponse).resolves.toMatchObject({
                ok: true,
                result: {
                    activeTabId: 'tab-2',
                    currentPage: 2,
                },
            });
            expect(workspace.handleGoToPage).toHaveBeenCalledWith(2);
            expect(h.workspace.handleGoToPage).not.toHaveBeenCalled();
        } finally {
            h.app.unmount();
        }
    });
});

describe('passive agent actions', () => {
    it.each([
        [
            'bookmarks.set_tree',
            {
                bookmarks: [
                    {
                        title: 'Proposed',
                        page: 2,
                    },
                ],
            },
            true,
        ],
        [
            'page_labels.preview',
            {
                ranges: [
                    {
                        startPage: 1,
                        style: 'D',
                        prefix: 'Preview-',
                        startNumber: 1,
                    },
                ],
            },
            false,
        ],
    ] as const)('keeps the selected tab and metadata unchanged for passive %s', async (id, input, dryRun) => {
        const options = createAgentOptions({
            tabId: 'tab-2',
            documentIdentity: ref(createDocumentIdentity()),
        });
        const agent = createDocumentWorkspaceAgent(options);
        const workspace = createWorkspace({ hasPdf: true }, { runAgentAction: agent.runAgentAction });
        const h = await mountAgentWorkspaceSnapshotHarness({ linkedWorkspace: workspace });
        try {
            const before = JSON.stringify({
                bookmarks: options.bookmarkItems.value,
                labels: options.pageLabelRanges.value,
            });
            const response = await h.submitCommand({
                requestId: requireRequestId('passive-action'),
                command: {
                    name: 'run_action',
                    arguments: {
                        tabId: requireTabId('tab-2'),
                        id,
                        input,
                        dryRun,
                    },
                },
            });
            expect(response.ok, response.error).toBe(true);
            expect(response.result).toMatchObject({
                activeTabId: 'tab-1',
                activePaneId: 'pane-1',
                targetTabId: 'tab-2',
            });
            expect(h.activeTabId.value).toBe('tab-1');
            expect(h.workspace.getToolbarSnapshot()).toMatchObject({
                currentPage: 1,
                totalPages: 3,
            });
            expect(
                JSON.stringify({
                    bookmarks: options.bookmarkItems.value,
                    labels: options.pageLabelRanges.value,
                }),
            ).toBe(before);
            expect(options.bookmarksDirty.value).toBe(false);
            expect(options.pageLabelsDirty.value).toBe(false);
        } finally {
            h.app.unmount();
        }
    });

    it.each(['action', 'resource'] as const)('reports a cold passive %s without activation or deferred execution', async (kind) => {
        const workspace = createWorkspace({ hasPdf: true });
        const h = await mountAgentWorkspaceSnapshotHarness({ linkedWorkspace: workspace });
        h.session.detachWorkspace('tab-2', workspace);
        try {
            const response = await h.submitCommand({
                requestId: requireRequestId('cold-passive'),
                command:
                    kind === 'action'
                        ? {
                              name: 'run_action',
                              arguments: {
                                  tabId: requireTabId('tab-2'),
                                  id: 'bookmarks.preview_tree',
                                  input: { entries: [] },
                              },
                          }
                        : {
                              name: 'read_resource',
                              arguments: {
                                  tabId: requireTabId('tab-2'),
                                  uri: 'evb://tabs/tab-2/bookmarks',
                              },
                          },
            });
            expect(response.ok).toBe(false);
            expect(response.error).toContain('not available without activating it');
            expect(h.activeTabId.value).toBe('tab-1');
            h.session.attachWorkspace('tab-2', workspace);
            await flushAsyncWork();
            expect(h.activeTabId.value).toBe('tab-1');
            expect(h.commandResponses).toEqual([response]);
        } finally {
            h.app.unmount();
        }
    });
});

describe('agent page-edit revision successors', () => {
    it.each([false, true])('keeps only its own rotation receipt, superseded=%s', async (superseded) => {
        const holder: { session?: IWorkspaceDocumentController } = {};
        const identity = ref<IDocumentRevisionInfo | null>(createDocumentIdentity());
        vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
        vi.stubGlobal('useState', () => ref([]));
        const workingCopyPath = ref(requireDocumentRef('/tmp/document.pdf'));
        const pageOps = usePageOperations({
            workingCopyPath,
            documentRevisionInfo: identity,
            ensureHistoryBaselineForMutation: async () => true,
            // The reload commits the revision the operation adopted from its result.
            reloadWorkingCopyIntoHistory: async () => {
                recommitIdentity(holder.session!, '/tmp/document.pdf', identity.value!);
                return true;
            },
            clearOcrCache: () => {},
            resetSearchCache: () => {},
        });
        const agent = createDocumentWorkspaceAgent(
            createAgentOptions({
                documentIdentity: identity,
                selectedThumbnailPages: ref([1]),
                handlePageRotate: async (pages, angle, receipt) => {
                    const result = await pageOps.rotatePages(pages, 3, angle, receipt);
                    if (superseded) {
                        identity.value = createDocumentIdentity('reader-revision', 3);
                        recommitIdentity(holder.session!, '/tmp/document.pdf', identity.value);
                    }
                    return result;
                },
            }),
        );
        const harness = await mountAgentWorkspaceSnapshotHarness({
            workspace: createWorkspace({ hasPdf: true }, { runAgentAction: agent.runAgentAction }),
        });
        holder.session = harness.session;
        const electronApi = (window as IWindowWithElectronApi).electronAPI!;
        vi.spyOn(electronApi.pageOps, 'rotate').mockResolvedValue({
            success: true,
            documentRevision: createDocumentIdentity('revision-2', 2),
        });
        const tabId = requireTabId('tab-1');
        const target = harness.session.createCommandTarget(tabId);
        const scope = {
            windowId: 1,
            tabId,
            commandTarget: target,
            documentRef: target.documentRef,
            documentIdentity: harness.firstIdentity,
            documentInstanceId: target.documentInstanceId ?? null,
        };
        try {
            const response = await harness.submitCommand({
                requestId: requireRequestId('review-rotate'),
                command: {
                    name: 'run_action',
                    arguments: {
                        id: 'page_ops.rotate_cw_selected',
                        tabId,
                    },
                },
                scope,
            });
            harness.commandResponses.length = 0;
            const nextScope = response.successor
                ? {
                      ...scope,
                      ...response.successor,
                  }
                : scope;
            const next = await harness.submitCommand({
                requestId: requireRequestId('review-next-command'),
                command: {
                    name: 'read_resource',
                    arguments: {
                        uri: 'evb://document/tab-1/state',
                        tabId,
                    },
                },
                scope: nextScope,
            });
            expect(response.ok).toBe(true);
            if (superseded) {
                expect(response.successor).toBeUndefined();
                expect(next).toMatchObject({
                    ok: false,
                    error: 'stale-command-target',
                });
            } else {
                expect(response.successor?.documentIdentity?.token).toBe('revision-2');
                expect(next.ok).toBe(true);
            }
        } finally {
            harness.app.unmount();
            vi.unstubAllGlobals();
        }
    });

    it('runs scoped background document actions without activating the inactive tab and refuses hidden visual actions without stealing focus', async () => {
        const backgroundWorkspace = createWorkspace(
            { hasPdf: true, currentPage: 1, totalPages: 4 },
            {
                runAgentAction: vi.fn(async (id: string) => ({ ok: true, action: id })),
            },
        );
        const h = await mountAgentWorkspaceSnapshotHarness({ linkedWorkspace: backgroundWorkspace });
        const tabId = requireTabId('tab-2');
        const target = h.session.createCommandTarget(tabId);
        const scope = {
            windowId: 1,
            tabId,
            commandTarget: target,
            documentRef: target.documentRef,
            documentIdentity: h.session.snapshot.value.identity.revisionInfo,
            documentInstanceId: target.documentInstanceId ?? null,
        };
        try {
            // Background document mutation on inactive mounted tab-2 succeeds without stealing focus from tab-1.
            const writeResult = await h.submitCommand({
                requestId: requireRequestId('scoped-bg-write'),
                command: {
                    name: 'run_action',
                    arguments: {
                        id: 'bookmarks.set_tree',
                        tabId,
                        input: { bookmarks: [] },
                    },
                },
                scope,
            });
            expect(writeResult.ok, writeResult.error).toBe(true);
            expect(h.activeTabId.value).toBe('tab-1');
            expect(backgroundWorkspace.runAgentAction).toHaveBeenCalledWith('bookmarks.set_tree', { bookmarks: [] }, {}, expect.anything());

            // In split view where tab-2 is visible in pane-2, visual capture and scoped activate_tab succeed without stealing focus from tab-1,
            // while dialog-hosted exports require tab-2 to be the active tab (WorkspaceSaveDialogHost gates dialogs on visible && isActive).
            const splitCaptureResult = await h.submitCommand({
                requestId: requireRequestId('scoped-split-capture'),
                command: {
                    name: 'run_action',
                    arguments: {
                        id: 'document.capture_page_image',
                        tabId,
                        input: { page: 1 },
                    },
                },
                scope,
            });
            expect(splitCaptureResult.ok, splitCaptureResult.error).toBe(true);
            expect(h.activeTabId.value).toBe('tab-1');

            const splitActivateResult = await h.submitCommand({
                requestId: requireRequestId('scoped-split-activate'),
                command: {
                    name: 'activate_tab',
                    arguments: { tabId },
                },
                scope,
            });
            expect(splitActivateResult.ok, splitActivateResult.error).toBe(true);
            expect(h.activeTabId.value).toBe('tab-1');

            const splitPrintCurrentResult = await h.submitCommand({
                requestId: requireRequestId('scoped-split-print-current'),
                command: {
                    name: 'run_action',
                    arguments: {
                        id: 'file.print_current_page',
                        tabId,
                        input: {},
                    },
                },
                scope,
            });
            expect(splitPrintCurrentResult.ok, splitPrintCurrentResult.error).toBe(true);
            expect(h.activeTabId.value).toBe('tab-1');

            for (const exportAction of ['export.images', 'export.multi_page_tiff'] as const) {
                const splitExportResult = await h.submitCommand({
                    requestId: requireRequestId(`scoped-split-${exportAction}`),
                    command: {
                        name: 'run_action',
                        arguments: {
                            id: exportAction,
                            tabId,
                            input: {},
                        },
                    },
                    scope,
                });
                expect(splitExportResult.ok).toBe(false);
                expect(splitExportResult.error).toContain('to be the active tab');
                expect(h.activeTabId.value).toBe('tab-1');
            }

            // Hide tab-2 behind tab-1 in the same pane: visual action, native picker insert, activate_tab, and navigation refuse without stealing focus.
            h.panes.value = [
                {
                    paneId: requirePaneId('pane-1'),
                    tabIds: [requireTabId('tab-1'), requireTabId('tab-2')],
                    activeTabId: requireTabId('tab-1'),
                },
            ];
            const hiddenInsertResult = await h.submitCommand({
                requestId: requireRequestId('scoped-hidden-insert-pages'),
                command: {
                    name: 'run_action',
                    arguments: {
                        id: 'page_ops.insert_pages',
                        tabId,
                        input: {},
                    },
                },
                scope,
            });
            expect(hiddenInsertResult.ok).toBe(false);
            expect(hiddenInsertResult.error).toContain('requires tab tab-2 to be visible');
            expect(h.activeTabId.value).toBe('tab-1');
            const hiddenActivateResult = await h.submitCommand({
                requestId: requireRequestId('scoped-hidden-activate'),
                command: {
                    name: 'activate_tab',
                    arguments: { tabId },
                },
                scope,
            });
            expect(hiddenActivateResult.ok).toBe(false);
            expect(hiddenActivateResult.error).toContain('requires it to be visible');
            expect(h.activeTabId.value).toBe('tab-1');
            const captureResult = await h.submitCommand({
                requestId: requireRequestId('scoped-hidden-capture'),
                command: {
                    name: 'run_action',
                    arguments: {
                        id: 'document.capture_page_image',
                        tabId,
                        input: { page: 1 },
                    },
                },
                scope,
            });
            expect(captureResult.ok).toBe(false);
            expect(captureResult.error).toContain('requires tab tab-2 to be visible');
            expect(h.activeTabId.value).toBe('tab-1');

            const navResult = await h.submitCommand({
                requestId: requireRequestId('scoped-hidden-nav'),
                command: {
                    name: 'go_to_page',
                    arguments: {
                        tabId,
                        page: 2,
                    },
                },
                scope,
            });
            expect(navResult.ok).toBe(false);
            expect(navResult.error).toContain('requires tab tab-2 to be visible');
            expect(h.activeTabId.value).toBe('tab-1');
        } finally {
            h.app.unmount();
        }
    });
});
