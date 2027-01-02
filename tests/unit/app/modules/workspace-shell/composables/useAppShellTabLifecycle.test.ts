import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { computed, effectScope, ref, shallowRef, type Ref } from 'vue';
import { requirePaneId, type IEditorPaneState } from '@contracts/editorPanes';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireTabId } from '@contracts/windowTabs';
import type { ITab } from '@app/types/tabs';
import type { IWorkspaceExpose } from '@app/types/workspaceExpose';
import type * as TRecentReadingViewModule from '@app/modules/workspace-shell/document-sessions/recentReadingView';
import { useAppShellTabLifecycle } from '@app/modules/workspace-shell/composables/useAppShellTabLifecycle';
import { usePageFileOperations } from '@app/modules/workspace-shell/composables/usePageFileOperations';
import { cast } from '@tests/helpers/cast';
import { createWorkspaceLayoutChange } from '@app/modules/workspace-shell/composables/workspaceLayoutChange';
import { createViewLayoutReceipt } from '@app/modules/workspace-shell/document-sessions/createDocumentViews';
import { createDocumentOpenSurfaceSession } from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import {
    createWorkspaceDocumentController,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type { IDocumentActivity, IDocumentActivityHolder } from '@app/modules/workspace-shell/documentActivity';
import type { TDirtyCloseDecision } from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';
import { createWorkspaceExposeFixture, setTestDocumentDirty } from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';
import { createDefaultWorkspaceToolbarSnapshot, createDefaultWorkspaceViewerCapabilities } from '@app/types/workspaceExpose';

vi.mock('@app/composables/useRuntimeErrorReports', () => ({ useRuntimeErrorReports: () => ({ reportRuntimeError: vi.fn() }) }));
const readingView = vi.hoisted(() => ({ remember: vi.fn(async () => undefined) }));
vi.mock('@app/modules/workspace-shell/document-sessions/recentReadingView', async (importOriginal) => ({
    ...(await importOriginal<typeof TRecentReadingViewModule>()),
    rememberReadingView: readingView.remember,
}));

const toastAdd = vi.hoisted(() => vi.fn((_options?: Record<string, unknown>) => ({ id: 'busy-toast' })));
const toastRemove = vi.hoisted(() => vi.fn());
const toastUpdate = vi.hoisted(() => vi.fn());
vi.stubGlobal('useToast', () => ({
    add: toastAdd,
    remove: toastRemove,
    update: toastUpdate,
}));
vi.stubGlobal('useTypedI18n', () => ({
    t: (key: string, params?: Record<string, unknown>) => (params === undefined ? key : `${key}:${JSON.stringify(params)}`),
}));

function createPane(id: string, activeTabId: string | null, tabIds: string[]): IEditorPaneState {
    return {
        paneId: requirePaneId(id),
        activeTabId: activeTabId === null ? null : requireTabId(activeTabId),
        tabIds: tabIds.map((tabId) => requireTabId(tabId)),
    };
}

function createDocumentSession(tabId: string, options: { dirty?: boolean } = {}) {
    return createWorkspaceDocumentController({
        tabId,
        assignment: {
            fileName: 'sample.pdf',
            originalPath: requireDocumentRef('/tmp/sample.pdf'),
            isDirty: options.dirty ?? false,
            isDjvu: false,
        },
    });
}

// A mounted workspace that holds a closeable document until it is closed.
function attachDocumentWorkspace(session: IWorkspaceDocumentController, expectedPersist: boolean) {
    const [tabId] = session.views.value.keys();
    session.getView(tabId!)?.publishToolbarSnapshot({
        ...createDefaultWorkspaceToolbarSnapshot(),
        hasPdf: true,
        viewerCapabilities: {
            ...createDefaultWorkspaceViewerCapabilities(),
            closeableDocument: true,
        },
    });
    const workspace = createWorkspaceExposeFixture({
        hasPdf: true,
        handleCloseFileFromUi: vi.fn(async (options?: Parameters<IWorkspaceExpose['handleCloseFileFromUi']>[0]) => {
            expect(options?.persist).toBe(expectedPersist);
            // The file session releases the document before the close commits.
            session.commitFile({
                originalPath: null,
                workingCopyPath: null,
                revisionInfo: null,
            });
            await options?.onCloseCommit?.();
            return true;
        }),
    });
    session.attachWorkspace(tabId!, workspace);
    return workspace;
}

function createLifecycle(options: {
    panes: Ref<IEditorPaneState[]>;
    tabs: Ref<ITab[]>;
    sessions: Record<string, IWorkspaceDocumentController>;
    documentContexts?: ReadonlyMap<IWorkspaceDocumentController, IDocumentActivityHolder>;
    isTabStartBusy?: (tabId: string) => boolean;
    cancelTabStartBusy?: (tabId: string) => (() => void) | undefined;
    activePaneId?: Ref<string | null>;
    activeTabId?: Ref<string | null>;
    decision?: TDirtyCloseDecision;
    closeTab?: (paneId: string, tabId: string) => void;
    closePane?: (paneId: string) => void;
    activateTab?: (paneId: string, tabId: string) => void;
}) {
    const getPaneById = (paneId: string | null | undefined) => options.panes.value.find((pane) => pane.paneId === paneId) ?? null;
    const requestDirtyTabCloseConfirmation = vi.fn(async () => options.decision ?? 'discard');
    const closeTab = vi.fn(options.closeTab ?? (() => {}));
    const documentSessionsByTabId = shallowRef(options.sessions);
    const layoutResizing = ref(false);
    const lifecycle = useAppShellTabLifecycle({
        panes: options.panes,
        tabs: options.tabs,
        activePaneId: options.activePaneId ?? ref(options.panes.value[0]?.paneId ?? null),
        activeTabId: options.activeTabId ?? ref(options.tabs.value[0]?.id ?? null),
        documentSessionsByTabId,
        documentContexts: options.documentContexts,
        isTabStartBusy: options.isTabStartBusy,
        cancelTabStartBusy: options.cancelTabStartBusy,
        workspaceRestoreTracker: {
            start: vi.fn(),
            finish: vi.fn(),
            has: vi.fn(() => false),
        },
        getPaneById,
        getTabById: (tabId: string | null | undefined) => options.tabs.value.find((tab) => tab.id === tabId) ?? null,
        getPaneByTabId: (tabId: string | null | undefined) =>
            options.panes.value.find((pane) => (tabId ? pane.tabIds.some((candidate) => candidate === tabId) : false)) ?? null,
        activatePane: vi.fn(),
        activateTab: vi.fn(options.activateTab ?? (() => {})),
        closeTab,
        closePane: vi.fn(options.closePane ?? (() => {})),
        requestDirtyTabCloseConfirmation,
        changeWorkspaceLayout: createWorkspaceLayoutChange({
            setWorkspaceLayoutResizing: (value) => {
                layoutResizing.value = value;
            },
            documentSessionsByTabId,
        }),
    });
    return {
        closeTab,
        layoutResizing,
        lifecycle,
        requestDirtyTabCloseConfirmation,
    };
}

describe('useAppShellTabLifecycle', () => {
    it('waits for page work before asking, deduplicates close clicks, and discards only after settlement', async () => {
        toastAdd.mockClear();
        toastRemove.mockClear();
        const session = createDocumentSession('tab-1');
        const workspace = attachDocumentWorkspace(session, false);
        const releaseMutation = Promise.withResolvers<undefined>();
        const mutationStarted = Promise.withResolvers<undefined>();
        const mutation = session.operationLease.runExclusive('page-operation', async () => {
            mutationStarted.resolve(undefined);
            await releaseMutation.promise;
            setTestDocumentDirty(session, true);
        });
        await mutationStarted.promise;
        const { lifecycle, requestDirtyTabCloseConfirmation } = createLifecycle({
            panes: ref([createPane('pane-1', 'tab-1', ['tab-1'])]),
            tabs: ref([{ id: 'tab-1' }]),
            sessions: { 'tab-1': session },
        });

        const firstClose = lifecycle.handleCloseTab('pane-1', 'tab-1');
        const repeatedClose = lifecycle.handleCloseTab('pane-1', 'tab-1');
        await Promise.resolve();

        expect(requestDirtyTabCloseConfirmation).not.toHaveBeenCalled();
        expect(workspace.handleCloseFileFromUi).not.toHaveBeenCalled();
        expect(toastAdd).toHaveBeenCalledWith(
            expect.objectContaining({
                color: 'info',
                title: 'pageOps.operationInProgress',
                description: 'notifications.closingWhenFinished',
            }),
        );

        releaseMutation.resolve(undefined);
        await Promise.all([mutation, firstClose, repeatedClose]);

        expect(requestDirtyTabCloseConfirmation).toHaveBeenCalledOnce();
        expect(toastRemove).toHaveBeenCalledOnce();
        expect(workspace.handleCloseFileFromUi).toHaveBeenCalledOnce();
        expect(session.snapshot.value).toMatchObject({
            phase: 'empty',
            dirty: false,
        });
        expect(session.snapshot.value.identity.fileName).toBeNull();
    });

    it('names a running batch page operation and lets the toast Cancel action unblock tab close', async () => {
        toastAdd.mockClear();
        toastRemove.mockClear();
        toastUpdate.mockClear();
        const session = createDocumentSession('tab-1');
        const workspace = attachDocumentWorkspace(session, false);
        const releaseMutation = Promise.withResolvers<undefined>();
        const mutationStarted = Promise.withResolvers<undefined>();
        const cancelPageOp = vi.fn(() => {
            activity.value = [];
            releaseMutation.resolve(undefined);
        });
        const activity = ref<readonly IDocumentActivity[]>([
            {
                id: 'page-op',
                kind: 'page-op',
                label: 'Delete Pages · 12 pages',
                cancel: cancelPageOp,
                surface: 'chip',
            },
        ]);
        const documentContexts = new Map([[session, { documentActivity: activity }]]);
        const mutation = session.operationLease.runExclusive('page-operation', async () => {
            mutationStarted.resolve(undefined);
            await releaseMutation.promise;
        });
        await mutationStarted.promise;

        const { lifecycle } = createLifecycle({
            panes: ref([createPane('pane-1', 'tab-1', ['tab-1'])]),
            tabs: ref([{ id: 'tab-1' }]),
            sessions: { 'tab-1': session },
            documentContexts,
        });

        const closing = lifecycle.handleCloseTab('pane-1', 'tab-1');
        await Promise.resolve();

        expect(workspace.handleCloseFileFromUi).not.toHaveBeenCalled();
        const toastOptions = toastAdd.mock.calls[0]?.[0] as {
            title?: string;
            description?: string;
            actions?: Array<{ label: string; onClick: () => void }>;
        };
        expect(toastOptions.title).toBe('Delete Pages · 12 pages');
        expect(toastOptions.description).toBe('notifications.closingWhenFinished');
        expect(toastOptions.actions).toHaveLength(1);
        expect(toastOptions.actions![0]!.label).toBe('notifications.cancelBlockingActivity:{"activity":"Delete Pages · 12 pages"}');

        toastOptions.actions![0]!.onClick();
        await Promise.all([mutation, closing]);

        expect(cancelPageOp).toHaveBeenCalledOnce();
        expect(toastRemove).toHaveBeenCalledOnce();
        expect(workspace.handleCloseFileFromUi).toHaveBeenCalledOnce();
    });

    it.each([
        { kind: 'raster-export' as const, label: 'Exporting images...' },
        { kind: 'docx-export' as const, label: 'Exporting DOCX...' },
        { kind: 'ocr' as const, label: 'OCR' },
        { kind: 'print-prep' as const, label: 'Preparing print...' },
        { kind: 'optimize' as const, label: 'Optimize PDF' },
        { kind: 'scan-cleanup' as const, label: 'Clean up scan' },
        { kind: 'djvu-convert' as const, label: 'Converting DjVu...' },
    ])(
        'waits for an active $kind without holding the lease, offers Cancel in the toast, and closes once canceled',
        async ({ kind, label }) => {
            toastAdd.mockClear();
            toastRemove.mockClear();
            toastUpdate.mockClear();
            const session = createDocumentSession('tab-1');
            const workspace = attachDocumentWorkspace(session, false);
            const cancelExport = vi.fn(() => {
                activity.value = [];
            });
            const activity = ref<readonly IDocumentActivity[]>([
                {
                    id: kind,
                    kind,
                    label,
                    cancel: cancelExport,
                    surface: 'chip',
                },
            ]);
            const documentContexts = new Map([[session, { documentActivity: activity }]]);
            const { lifecycle } = createLifecycle({
                panes: ref([createPane('pane-1', 'tab-1', ['tab-1'])]),
                tabs: ref([{ id: 'tab-1' }]),
                sessions: { 'tab-1': session },
                documentContexts,
            });

            expect(session.operationLease.isBusy.value).toBe(false);
            const closing = lifecycle.handleCloseTab('pane-1', 'tab-1');
            await Promise.resolve();

            expect(workspace.handleCloseFileFromUi).not.toHaveBeenCalled();
            const toastOptions = toastAdd.mock.calls[0]?.[0] as {
                title?: string;
                actions?: Array<{ label: string; onClick: () => void }>;
            };
            expect(toastOptions.title).toBe(label);
            expect(toastOptions.actions?.[0]?.label).toBe(`notifications.cancelBlockingActivity:${JSON.stringify({ activity: label })}`);

            toastOptions.actions![0]!.onClick();
            await closing;

            expect(cancelExport).toHaveBeenCalledOnce();
            expect(toastRemove).toHaveBeenCalledOnce();
            expect(workspace.handleCloseFileFromUi).toHaveBeenCalledOnce();
        },
    );

    it('does not block tab close on a settled Optimize row', async () => {
        toastAdd.mockClear();
        const session = createDocumentSession('tab-1');
        const workspace = attachDocumentWorkspace(session, false);
        const activity = ref<readonly IDocumentActivity[]>([
            {
                id: 'optimize',
                kind: 'optimize',
                label: 'Optimize PDF',
                detail: 'Optimized copy ready',
                surface: 'chip',
                settled: 'success',
            },
        ]);
        const documentContexts = new Map([[session, { documentActivity: activity }]]);
        const { lifecycle } = createLifecycle({
            panes: ref([createPane('pane-1', 'tab-1', ['tab-1'])]),
            tabs: ref([{ id: 'tab-1' }]),
            sessions: { 'tab-1': session },
            documentContexts,
        });

        await lifecycle.handleCloseTab('pane-1', 'tab-1');

        expect(toastAdd).not.toHaveBeenCalled();
        expect(workspace.handleCloseFileFromUi).toHaveBeenCalledOnce();
    });

    it('waits before closing a Start tab that is combining files, offers Cancel in the toast, and closes once canceled', async () => {
        toastAdd.mockClear();
        toastRemove.mockClear();
        toastUpdate.mockClear();
        const cancelCombine = vi.fn(() => {
            startBusyCancel.value = new Map();
        });
        const startBusyCancel = ref(new Map<string, (() => void) | undefined>([['tab-combine', cancelCombine]]));
        const session1 = createDocumentSession('tab-1');
        const session2 = createWorkspaceDocumentController({ tabId: 'tab-combine' });
        const panes = ref<IEditorPaneState[]>([createPane('pane-1', 'tab-combine', ['tab-1', 'tab-combine'])]);
        const tabs = ref<ITab[]>([{ id: 'tab-1' }, { id: 'tab-combine' }]);
        const { lifecycle, closeTab } = createLifecycle({
            panes,
            tabs,
            sessions: { 'tab-1': session1, 'tab-combine': session2 },
            isTabStartBusy: (tabId) => startBusyCancel.value.has(tabId),
            cancelTabStartBusy: (tabId) => startBusyCancel.value.get(tabId),
        });

        const closing = lifecycle.handleCloseTab('pane-1', 'tab-combine');
        await Promise.resolve();

        expect(closeTab).not.toHaveBeenCalled();
        const toastOptions = toastAdd.mock.calls[0]?.[0] as {
            title?: string;
            description?: string;
            actions?: Array<{ label: string; onClick: () => void }>;
        };
        expect(toastOptions.title).toBe('combinePdf.title');
        expect(toastOptions.description).toBe('notifications.closingWhenFinished');
        expect(toastOptions.actions?.[0]?.label).toBe(
            `notifications.cancelBlockingActivity:${JSON.stringify({ activity: 'combinePdf.title' })}`,
        );

        toastOptions.actions![0]!.onClick();
        await closing;

        expect(cancelCombine).toHaveBeenCalledOnce();
        expect(toastRemove).toHaveBeenCalledOnce();
        expect(closeTab).toHaveBeenCalledWith('pane-1', 'tab-combine');
    });

    it('waits for a running OCR or Optimize job before switching to another file in the same tab, and switches immediately when idle', async () => {
        toastAdd.mockClear();
        toastRemove.mockClear();
        const session = createDocumentSession('tab-1');
        const cancelOcr = vi.fn(() => {
            activity.value = [];
        });
        const activity = ref<readonly IDocumentActivity[]>([
            {
                id: 'ocr',
                kind: 'ocr',
                label: 'OCR',
                cancel: cancelOcr,
                surface: 'chip',
            },
        ]);
        const openFileDirect = vi.fn(async () => ({
            status: 'opened' as const,
            result: {
                kind: 'pdf' as const,
                originalPath: requireDocumentRef('/tmp/next.pdf'),
                workingPath: requireDocumentRef('/tmp/next-work.pdf'),
            },
        }));
        const scope = effectScope();
        onTestFinished(() => scope.stop());
        const fileOps = scope.run(() =>
            usePageFileOperations({
                tabId: 'tab-1',
                pdfSrc: ref(new Blob(['%PDF-1.7'])),
                hasDocument: ref(true),
                isAnySaving: ref(false),
                isHistoryBusy: ref(false),
                isExportingDocx: ref(false),
                isAnyAnnotationNoteSaving: ref(false),
                isDocumentOperationInProgress: session.operationLease.isBusy,
                documentActivity: activity,
                annotationNoteWindows: ref([]),
                hasPendingUnsavedChanges: computed(() => false),
                annotationDirty: ref(false),
                isDirty: ref(false),
                pageLabelsDirty: ref(false),
                bookmarksDirty: ref(false),
                persistAllAnnotationNotes: async () => true,
                handleSave: async () => true,
                runWithDocumentOperationLease: session.operationLease.runExclusive,
                pickFileToOpen: async () => null,
                openFile: async () => ({ status: 'cancelled' }),
                openFileDirect,
                openFileDirectBatch: async () => ({ status: 'cancelled' }),
                closeFile: () => {},
                closeAllDropdowns: () => {},
                emitOpenInNewTab: () => {},
                runDocumentOpen: async (_request, run) => (await run()).status === 'opened',
            }),
        )!;

        const switching = fileOps.handleOpenFileDirectWithPersist(requireDocumentRef('/tmp/next.pdf'));
        await Promise.resolve();

        expect(openFileDirect).not.toHaveBeenCalled();
        const toastOptions = toastAdd.mock.calls[0]?.[0] as {
            title?: string;
            description?: string;
            actions?: Array<{ label: string; onClick: () => void }>;
        };
        expect(toastOptions.title).toBe('OCR');
        expect(toastOptions.description).toBe('notifications.switchingAfterPageProcessing');
        expect(toastOptions.actions?.[0]?.label).toBe('notifications.cancelBlockingActivity:{"activity":"OCR"}');

        toastOptions.actions![0]!.onClick();
        await expect(switching).resolves.toBe(true);
        expect(cancelOcr).toHaveBeenCalledOnce();
        expect(toastRemove).toHaveBeenCalledOnce();
        expect(openFileDirect).toHaveBeenCalledOnce();

        // Idle (or settled Optimize) switches immediately without showing any busy toast.
        toastAdd.mockClear();
        activity.value = [
            {
                id: 'optimize',
                kind: 'optimize',
                label: 'Optimize PDF',
                surface: 'chip',
                settled: 'success',
            },
        ];
        await expect(fileOps.handleOpenFileDirectWithPersist(requireDocumentRef('/tmp/third.pdf'))).resolves.toBe(true);
        expect(toastAdd).not.toHaveBeenCalled();
        expect(openFileDirect).toHaveBeenCalledTimes(2);
    });

    it('closes one linked view without prompting or waiting for exports while keeping the other view open', async () => {
        toastAdd.mockClear();
        const session = createDocumentSession('tab-a', { dirty: true });
        session.addView('tab-b');
        const workspace = attachDocumentWorkspace(session, false);
        const activity = ref<readonly IDocumentActivity[]>([
            {
                id: 'raster-export',
                kind: 'raster-export',
                label: 'Exporting images...',
                cancel: vi.fn(),
                surface: 'chip',
            },
        ]);
        const documentContexts = new Map([[session, { documentActivity: activity }]]);
        const panes = ref<IEditorPaneState[]>([createPane('pane-1', 'tab-a', ['tab-a', 'tab-b'])]);
        const tabs = ref<ITab[]>([{ id: 'tab-a' }, { id: 'tab-b' }]);
        const { lifecycle, closeTab, requestDirtyTabCloseConfirmation } = createLifecycle({
            panes,
            tabs,
            sessions: { 'tab-a': session, 'tab-b': session },
            documentContexts,
        });

        await lifecycle.handleCloseTab('pane-1', 'tab-a');

        expect(toastAdd).not.toHaveBeenCalled();
        expect(requestDirtyTabCloseConfirmation).not.toHaveBeenCalled();
        expect(workspace.handleCloseFileFromUi).not.toHaveBeenCalled();
        expect(closeTab).toHaveBeenCalledWith('pane-1', 'tab-a');
        expect(session.snapshot.value).toMatchObject({ phase: 'presented', dirty: true });
    });

    it('saves a dirty document before closing when the user chooses Save', async () => {
        const session = createDocumentSession('tab-1', { dirty: true });
        const workspace = attachDocumentWorkspace(session, true);
        const { lifecycle, requestDirtyTabCloseConfirmation } = createLifecycle({
            panes: ref([createPane('pane-1', 'tab-1', ['tab-1'])]),
            tabs: ref([{ id: 'tab-1' }]),
            sessions: { 'tab-1': session },
            decision: 'save',
        });

        await lifecycle.handleCloseTab('pane-1', 'tab-1');

        expect(requestDirtyTabCloseConfirmation).toHaveBeenCalledWith('tab-1');
        expect(workspace.handleCloseFileFromUi).toHaveBeenCalledOnce();
    });

    it('keeps a dirty document open when the user cancels', async () => {
        const session = createDocumentSession('tab-1', { dirty: true });
        const workspace = attachDocumentWorkspace(session, false);
        const { lifecycle } = createLifecycle({
            panes: ref([createPane('pane-1', 'tab-1', ['tab-1'])]),
            tabs: ref([{ id: 'tab-1' }]),
            sessions: { 'tab-1': session },
            decision: 'cancel',
        });

        await lifecycle.handleCloseTab('pane-1', 'tab-1');

        expect(workspace.handleCloseFileFromUi).not.toHaveBeenCalled();
        expect(session.snapshot.value).toMatchObject({
            phase: 'presented',
            dirty: true,
        });
    });

    it('keeps closing available when the user leaves the replacement before its view mounts', async () => {
        const panes = ref<IEditorPaneState[]>([createPane('pane-1', 'tab-3', ['tab-1', 'tab-2', 'tab-3'])]);
        const tabs = ref<ITab[]>([{ id: 'tab-1' }, { id: 'tab-2' }, { id: 'tab-3' }]);
        const activeTabId = ref<string | null>('tab-3');
        const sessions = Object.fromEntries(
            ['tab-1', 'tab-2', 'tab-3'].map((tabId) => [tabId, createWorkspaceDocumentController({ tabId })]),
        );
        let replacementShown: () => void = () => {};
        const replacementShownPromise = new Promise<void>((resolve) => {
            replacementShown = resolve;
        });
        const { lifecycle } = createLifecycle({
            panes,
            tabs,
            sessions,
            activeTabId,
            activateTab: (_paneId, tabId) => {
                activeTabId.value = tabId;
                panes.value[0]!.activeTabId = requireTabId(tabId);
                if (tabId === 'tab-2') {
                    replacementShown();
                }
            },
            closeTab: (_paneId, tabId) => {
                panes.value[0]!.tabIds = panes.value[0]!.tabIds.filter((candidate) => candidate !== tabId);
                tabs.value = tabs.value.filter((tab) => tab.id !== tabId);
            },
        });

        const closing = lifecycle.handleCloseTab('pane-1', 'tab-3');
        await replacementShownPromise;
        // The user selects the first tab; the replacement's view never mounts.
        activeTabId.value = 'tab-1';
        panes.value[0]!.activeTabId = requireTabId('tab-1');
        await closing;

        expect(sessions['tab-2']!.getView('tab-2')?.mountedWorkspace.value).toBeNull();
        expect(lifecycle.isTabTransitionBusy.value).toBe(false);
        expect(tabs.value.map((tab) => tab.id)).toEqual(['tab-1', 'tab-2']);

        await lifecycle.handleCloseTab('pane-1', 'tab-1');

        expect(tabs.value.map((tab) => tab.id)).toEqual(['tab-2']);
    });

    it('asks about unsaved work when the other view lets go of the document while this view closes', async () => {
        const session = createDocumentSession('tab-a', { dirty: true });
        session.addView('tab-b');
        const workspace = attachDocumentWorkspace(session, false);
        const panes = ref<IEditorPaneState[]>([createPane('pane-1', 'tab-b', ['tab-a', 'tab-b'])]);
        const tabs = ref<ITab[]>([{ id: 'tab-a' }, { id: 'tab-b' }]);
        const { lifecycle, requestDirtyTabCloseConfirmation } = createLifecycle({
            panes,
            tabs,
            sessions: {
                'tab-a': session,
                'tab-b': session,
            },
        });
        const remembered = Promise.withResolvers<undefined>();
        readingView.remember.mockReturnValueOnce(remembered.promise);

        const closing = lifecycle.handleCloseTab('pane-1', 'tab-a');
        await vi.waitFor(() => expect(readingView.remember).toHaveBeenCalled());
        // Tab B opens another file meanwhile and leaves this document.
        session.removeView('tab-b');
        remembered.resolve(undefined);
        await closing;

        expect(requestDirtyTabCloseConfirmation).toHaveBeenCalledWith('tab-a');
        expect(workspace.handleCloseFileFromUi).toHaveBeenCalled();
    });
    it('closes a tab whose document is still opening and ends the open', async () => {
        const session = createWorkspaceDocumentController({ tabId: 'tab-1' });
        const workspace = createWorkspaceExposeFixture({
            handleCloseFileFromUi: vi.fn(async (options?: Parameters<IWorkspaceExpose['handleCloseFileFromUi']>[0]) => {
                await options?.onCloseCommit?.();
                return true;
            }),
        });
        session.attachWorkspace('tab-1', workspace as IWorkspaceExpose);
        const open = session.runOpen(
            {
                kind: 'open',
                target: {
                    fileName: 'dictionary.pdf',
                    originalPath: requireDocumentRef('/docs/dictionary.pdf'),
                },
            },
            () => new Promise<null>(() => {}),
        );
        const { lifecycle } = createLifecycle({
            panes: ref([createPane('pane-1', 'tab-1', ['tab-1'])]),
            tabs: ref([{ id: 'tab-1' }]),
            sessions: { 'tab-1': session },
        });

        await lifecycle.handleCloseTab('pane-1', 'tab-1');

        await expect(open.finished).resolves.toEqual({ status: 'superseded' });
        expect(session.snapshot.value.activeTransaction).toBeNull();
        expect(session.snapshot.value.phase).toBe('empty');
        expect(lifecycle.isTabTransitionBusy.value).toBe(false);
    });
});

describe('workspace layout change', () => {
    it('raises no fence for a change that moves no pane, and releases it when a change fails', async () => {
        const fences: boolean[] = [];
        const change = createWorkspaceLayoutChange({
            setWorkspaceLayoutResizing: (value) => {
                fences.push(value);
            },
            documentSessionsByTabId: shallowRef({}),
        });

        await change(() => undefined);
        expect(fences).toEqual([]);

        await expect(
            change(async (enter) => {
                await enter();
                throw new Error('split failed');
            }),
        ).rejects.toThrow('split failed');
        expect(fences).toEqual([true, false]);
    });
});
describe('view layout receipt', () => {
    function createReceipt(phase: 'presented' | 'opening', surface = createDocumentOpenSurfaceSession()) {
        const scope = effectScope();
        const isShown = ref(true);
        const viewerPlaced = vi.fn(async () => undefined);
        const whenLayoutPlaced = scope.run(() =>
            createViewLayoutReceipt({
                controller: cast<IWorkspaceDocumentController>({ snapshot: ref({ phase }) }),
                openSurface: surface,
                isShown,
                viewer: () => ({ whenLayoutPlaced: viewerPlaced }),
            }),
        )!;
        onTestFinished(() => scope.stop());
        return {
            isShown,
            scope,
            surface,
            viewerPlaced,
            whenLayoutPlaced,
        };
    }

    it('does not hold a layout change on an open that is still reading its file', async () => {
        const view = createReceipt('opening');
        // The source view's surface opens while the file read is held.
        view.surface.begin({
            documentId: 'held.pdf',
            documentRevision: 'open-intent:held',
            provisional: true,
        });
        expect(view.surface.navigationTicket.value).not.toBeNull();

        await view.whenLayoutPlaced();

        expect(view.viewerPlaced).toHaveBeenCalledOnce();
    });

    it.each(['unmounted', 'hidden'] as const)('settles at once and stops watching when the opening view is %s', async (end) => {
        const view = createReceipt('presented');
        view.surface.begin(
            {
                documentId: 'sample.pdf',
                documentRevision: 'open-intent:view',
                provisional: true,
            },
            null,
            3,
        );
        const ticket = view.surface.navigationTicket.value!;
        let settled = false;
        const receipt = view.whenLayoutPlaced().then(() => {
            settled = true;
        });
        await Promise.resolve();
        expect(settled).toBe(false);

        if (end === 'unmounted') {
            view.scope.stop();
        } else {
            view.isShown.value = false;
        }
        await receipt;

        expect(settled).toBe(true);
        expect(view.viewerPlaced).not.toHaveBeenCalled();
        expect(ticket.signal.aborted).toBe(false);
    });
});
