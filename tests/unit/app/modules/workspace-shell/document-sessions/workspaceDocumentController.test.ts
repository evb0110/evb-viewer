import {afterEach, describe, expect, it, vi} from 'vitest';
import {ref} from 'vue';
import type {FailureReceipt} from '@contracts/diagnostics/failureReceipt';
import {requireDocumentRef, type TDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {requireEpochMs} from '@contracts/timestamps';
import type {ITab} from '@app/types/tabs';
import {createDefaultWorkspaceToolbarSnapshot} from '@app/types/workspaceExpose';
import {didFinishOpen, type TWorkspaceOpenFinish} from '@app/types/documentOpenOutcome';
import {
    createWorkspaceDocumentController,
    describeTabDocument,
    snapshotOccupiesTab,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {useWorkspaceDocumentSessions} from '@app/modules/workspace-shell/document-sessions/useWorkspaceDocumentSessions';
import {describeDocumentTarget} from '@app/modules/workspace-shell/document-sessions/describeDocumentTarget';
import {useAppShellWorkspaceRouting} from '@app/modules/workspace-shell/composables/useAppShellWorkspaceRouting';
import {createWorkspaceExposeFixture} from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';
import {readToastDescription} from '@tests/helpers/toastDescription';

describe('workspace document operation lease', () => {
    it('reports a background recovery copy as busy but not foreground busy', async () => {
        const {operationLease} = createWorkspaceDocumentController({tabId: 'tab-lease'});
        const recovery = Promise.withResolvers<void>();
        const save = Promise.withResolvers<void>();

        const recoveryRun = operationLease.runExclusive('recovery-snapshot', () => recovery.promise);
        expect(operationLease.isBusy.value).toBe(true);
        expect(operationLease.isForegroundBusy.value).toBe(false);

        const saveRun = operationLease.runExclusive('save', () => save.promise);
        expect(operationLease.isForegroundBusy.value).toBe(true);

        recovery.resolve();
        await recoveryRun;
        expect(operationLease.isForegroundBusy.value).toBe(true);

        save.resolve();
        await saveRun;
        expect(operationLease.isBusy.value).toBe(false);
        expect(operationLease.isForegroundBusy.value).toBe(false);
    });
});

describe('workspace document controller views', () => {
    it('makes the tab empty at the close commit while file cleanup is pending', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
        controller.assign({
            fileName: 'closed.pdf',
            originalPath: requireDocumentRef('/docs/closed.pdf'),
            isDirty: false,
            isDjvu: false,
        });
        const cleanup = Promise.withResolvers<boolean>();
        controller.attachWorkspace(
            'tab-1',
            createWorkspaceExposeFixture({
                handleCloseFileFromUi: async (options) => {
                    await options?.onCloseCommit?.();
                    return cleanup.promise;
                },
            }),
        );
        const closing = controller.close({});
        await vi.waitFor(() => expect(controller.snapshot.value.phase).toBe('empty'));
        expect(snapshotOccupiesTab(controller.snapshot.value)).toBe(false);
        cleanup.resolve(true);
        await expect(closing).resolves.toBe(true);
    });

    it('occupies an empty tab before mounting and presents the claimed open', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
        const target = {
            fileName: 'moved.pdf',
            originalPath: requireDocumentRef('/docs/moved.pdf'),
        };
        const transactionId = controller.claimOpen({
            kind: 'open',
            target,
        });
        expect(snapshotOccupiesTab(controller.snapshot.value)).toBe(true);
        const opened = controller.runOpen(
            {
                kind: 'open',
                target,
                transactionId,
            },
            async () => {
                controller.commitFile({
                    ...target,
                    isDjvu: false,
                    revisionInfo: null,
                });
                return {presentation: Promise.resolve({status: 'presented'})};
            },
        );
        await expect(didFinishOpen(opened)).resolves.toBe(true);
        expect(controller.snapshot.value.phase).toBe('presented');
        expect(controller.snapshot.value.identity.fileName).toBe('moved.pdf');
    });

    it('ends an open as failed and gives the tab back when its presentation rejects', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
        const opened = controller.runOpen(
            {
                kind: 'open',
                target: {
                    fileName: 'broken.pdf',
                    originalPath: requireDocumentRef('/docs/broken.pdf'),
                },
            },
            async () => ({presentation: Promise.reject(new Error('The renderer receipt failed.'))}),
        );

        await expect(opened.finished).resolves.toEqual({
            status: 'failed',
            failure: null,
        });
        expect(controller.snapshot.value.activeTransaction).toBeNull();
        expect(controller.snapshot.value.phase).toBe('empty');
    });

    it('refuses a superseded claim even when a newer open has the same source', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
        const target = {
            fileName: 'same.pdf',
            originalPath: requireDocumentRef('/docs/same.pdf'),
        };
        const transactionId = controller.claimOpen({
            kind: 'open',
            target,
        });
        const newer = controller.runOpen(
            {
                kind: 'open',
                target,
            },
            async () => {
                controller.commitFile({
                    ...target,
                    isDjvu: false,
                    revisionInfo: null,
                });
                return {presentation: Promise.resolve({status: 'presented'})};
            },
        );
        await newer.finished;
        const instance = controller.snapshot.value.identity.documentInstanceId;
        await expect(
            controller.runOpen(
                {
                    kind: 'open',
                    target,
                    transactionId,
                },
                async () => {
                    controller.commitFile({
                        ...target,
                        isDjvu: false,
                        revisionInfo: null,
                    });
                    return {presentation: Promise.resolve({status: 'presented'})};
                },
            ).finished,
        ).resolves.toEqual({status: 'superseded'});
        expect(controller.snapshot.value.identity.fileName).toBe('same.pdf');
        expect(controller.snapshot.value.identity.documentInstanceId).toBe(instance);
        expect(controller.snapshot.value.phase).toBe('presented');
    });

    it.each(['save-as', 'conversion'])('keeps the admitted lifetime when %s adopts a new path and revision', (operation) => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
        controller.assign({
            fileName: operation === 'conversion' ? 'source.djvu' : 'source.pdf',
            originalPath: requireDocumentRef(operation === 'conversion' ? '/docs/source.djvu' : '/docs/source.pdf'),
            isDirty: true,
            isDjvu: operation === 'conversion',
        });
        const admitted = controller.snapshot.value.identity;
        const savedPath = requireDocumentRef('/docs/saved.pdf');
        const workingPath = requireDocumentRef('/working/saved.pdf');
        controller.commitFile({
            originalPath: savedPath,
            isDjvu: false,
            revisionInfo: {
                version: 1,
                token: requireDocumentRevisionToken('saved-revision-2'),
                documentRef: workingPath,
                authority: 'electron-working-copy',
                contentRevision: 2,
                mintedAt: requireEpochMs(1_790_000_000_000),
            },
        });
        expect(controller.snapshot.value.identity).toMatchObject({
            documentSessionKey: admitted.documentSessionKey,
            documentInstanceId: admitted.documentInstanceId,
            originalPath: savedPath,
            workingCopyPath: workingPath,
            isDjvu: false,
            revisionInfo: {token: 'saved-revision-2'},
        });
    });

    it.each(['/docs/source.pdf', '/docs/replacement.pdf'])(
        'rejects the old target when a fresh open adopts %s before presentation',
        async (path) => {
            const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
            controller.assign({
                fileName: 'source.pdf',
                originalPath: requireDocumentRef('/docs/source.pdf'),
                isDirty: false,
                isDjvu: false,
            });
            const admitted = controller.snapshot.value.identity;
            const oldTarget = controller.createCommandTarget('tab-1');
            const target = {
                originalPath: requireDocumentRef(path),
                fileName: 'opened.pdf',
            };
            const presented = Promise.withResolvers<{status: 'presented'}>();
            const transactionId = controller.claimOpen({
                kind: 'open',
                target,
            });
            const opened = controller.runOpen(
                {
                    kind: 'open',
                    target,
                    transactionId,
                },
                async () => ({presentation: presented.promise}),
            );
            expect(controller.validateCommandTarget(oldTarget).ok).toBe(false);
            // The old document's own Save, answering the open's dirty prompt, stays that document.
            controller.commitFile({
                originalPath: requireDocumentRef('/docs/source.pdf'),
                revisionInfo: {
                    version: 1,
                    token: requireDocumentRevisionToken('saved-before-switch'),
                    documentRef: requireDocumentRef('/working/source.pdf'),
                    authority: 'electron-working-copy',
                    contentRevision: 2,
                    mintedAt: requireEpochMs(1_790_000_000_000),
                },
            });
            expect(controller.snapshot.value.identity).toMatchObject({
                documentSessionKey: admitted.documentSessionKey,
                documentInstanceId: admitted.documentInstanceId,
            });
            controller.commitFile(
                {
                    ...target,
                    isDjvu: false,
                    revisionInfo: null,
                },
                transactionId,
            );
            expect(controller.snapshot.value.identity.documentSessionKey).not.toBe(admitted.documentSessionKey);
            expect(controller.snapshot.value.identity.documentInstanceId).not.toBe(admitted.documentInstanceId);
            expect(controller.snapshot.value.activeTransaction?.kind).toBe('open');
            expect(controller.validateCommandTarget(oldTarget).ok).toBe(false);
            presented.resolve({status: 'presented'});
            await opened.finished;
            expect(controller.snapshot.value.phase).toBe('presented');
            expect(controller.validateCommandTarget(oldTarget).ok).toBe(false);
        },
    );

    it('resumes the retained checkpoint lifetime through working-copy restore and presentation', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
        const sourcePath = requireDocumentRef('/docs/source.pdf');
        const workingPath = requireDocumentRef('/working/recovered.pdf');
        controller.assign({
            fileName: 'source.pdf',
            originalPath: sourcePath,
            recoveryWorkingCopyPath: workingPath,
            isDirty: true,
            isDjvu: false,
        });
        const admitted = controller.snapshot.value.identity;
        const presented = Promise.withResolvers<{status: 'presented'}>();
        const restored = controller.runOpen(
            {
                kind: 'restore',
                target: {originalPath: sourcePath},
            },
            async () => ({presentation: presented.promise}),
        );
        controller.commitFile({
            originalPath: sourcePath,
            isDjvu: false,
            revisionInfo: {
                version: 1,
                token: requireDocumentRevisionToken('restored-revision-1'),
                documentRef: workingPath,
                authority: 'electron-working-copy',
                contentRevision: 1,
                mintedAt: requireEpochMs(1_790_000_000_000),
            },
        });
        expect(controller.snapshot.value.identity.documentSessionKey).toBe(admitted.documentSessionKey);
        expect(controller.snapshot.value.identity.documentInstanceId).toBe(admitted.documentInstanceId);
        presented.resolve({status: 'presented'});
        await restored.finished;
        expect(controller.snapshot.value.identity.documentSessionKey).toBe(admitted.documentSessionKey);
        expect(controller.snapshot.value.identity.documentInstanceId).toBe(admitted.documentInstanceId);
        expect(controller.snapshot.value.recoveryWorkingCopyPath).toBeNull();
        expect(controller.snapshot.value.dirty).toBe(true);
    });

    it('retires a mounted view on removal: its workspace is gone and later mounts are refused', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
        controller.addView('tab-2');
        const view = controller.getView('tab-2')!;
        const workspace = createWorkspaceExposeFixture();
        controller.attachWorkspace('tab-2', workspace);
        expect(await view.whenMounted()).toBe(workspace);

        expect(controller.removeView('tab-2')).toBe(1);

        expect(controller.getView('tab-2')).toBeNull();
        expect(view.mountedWorkspace.value).toBeNull();
        expect(await view.whenMounted()).toBeNull();
        controller.attachWorkspace('tab-2', workspace);
        expect(view.mountedWorkspace.value).toBeNull();
    });

    it('shows its mounted workspace toolbar live and keeps the last one while unmounted', () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
        const view = controller.getView('tab-1')!;
        const toolbar = ref({
            ...createDefaultWorkspaceToolbarSnapshot(),
            hasPdf: true,
            currentPage: 2,
            totalPages: 4,
        });
        const workspace = createWorkspaceExposeFixture({getToolbarSnapshot: () => toolbar.value});
        controller.attachWorkspace('tab-1', workspace);
        expect(view.toolbarSnapshot.value).toMatchObject({hasPdf: true, currentPage: 2});

        toolbar.value = {...toolbar.value, currentPage: 3};
        expect(view.toolbarSnapshot.value.currentPage).toBe(3);

        controller.detachWorkspace('tab-1', workspace);
        toolbar.value = createDefaultWorkspaceToolbarSnapshot();
        expect(view.toolbarSnapshot.value).toMatchObject({hasPdf: true, currentPage: 3});

        // Mounted again after its document closed, the view shows Start's toolbar.
        controller.attachWorkspace('tab-1', workspace);
        expect(view.toolbarSnapshot.value.hasPdf).toBe(false);
    });

    it('answers a pending mount waiter of a removed, never-mounted view with null', async () => {
        const controller = createWorkspaceDocumentController({tabId: 'tab-1'});
        const view = controller.getView('tab-1')!;
        const pending = view.whenMounted();

        expect(controller.removeView('tab-1')).toBe(0);

        await expect(pending).resolves.toBeNull();
        await expect(view.whenMounted()).resolves.toBeNull();
    });
});

const toastAdd = vi.fn();
vi.stubGlobal('useToast', () => ({add: toastAdd}));

afterEach(() => {
    toastAdd.mockClear();
});

const receipt = {
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'RENDERER_PDF_DOCUMENT_LOAD_FAILED',
    occurredAt: requireEpochMs(1_790_000_000_000),
    severity: 'error',
} as FailureReceipt;

function createSessions() {
    const tabs = ref<ITab[]>([{id: 'tab-1'}]);
    const sessions = useWorkspaceDocumentSessions({
        activeTabId: ref('tab-1'),
        tabs,
    });
    return {
        session: sessions.getSession('tab-1')!,
        tabs,
    };
}

function openThatFails(failure: FailureReceipt | null) {
    const {session, tabs} = createSessions();
    const opened = session.runOpen(
        {
            kind: 'open',
            target: {
                fileName: 'gone.pdf',
                originalPath: requireDocumentRef('/docs/gone.pdf'),
            },
        },
        async () => {
            session.markFailed({
                message: 'The file was moved or deleted.',
                failure,
            });
            return null;
        },
    );
    return {
        opened: didFinishOpen(opened),
        tabs,
    };
}

describe('a tab whose open fails', () => {
    it('tells why once, naming the file, even when the tab is then removed', async () => {
        const {opened, tabs} = openThatFails(receipt);
        await expect(opened).resolves.toBe(false);
        tabs.value = [];

        expect(toastAdd).toHaveBeenCalledOnce();
        const toast = toastAdd.mock.calls[0]?.[0];
        expect(toast).toMatchObject({
            id: receipt.eventId,
            color: 'error',
            title: 'errors.file.open',
        });
        expect(readToastDescription(toast.description)).toBe('gone.pdf: The file was moved or deleted.\nerrors.runtime.errorId: 01234567');
    });

    it('tells an expected outcome without a receipt as a warning with nothing to copy', async () => {
        const {opened} = openThatFails(null);
        await opened;

        expect(toastAdd).toHaveBeenCalledOnce();
        expect(toastAdd.mock.calls[0]?.[0]).toEqual({
            color: 'warning',
            icon: 'i-ph-warning',
            title: 'errors.file.open',
            description: 'gone.pdf: The file was moved or deleted.',
        });
    });
});

// The shell's tabs and the real document controllers, with a New Tab that is
// active and whose workspace chunk has not arrived yet.
function createRoutingToNewTab() {
    const tabs = ref<ITab[]>([{id: 'tab-start'}, {id: 'tab-new'}]);
    const activeTabId = ref<string | null>('tab-new');
    const documentSessions = useWorkspaceDocumentSessions({
        activeTabId,
        tabs,
    });
    let created = 0;
    const routing = useAppShellWorkspaceRouting({
        activePaneId: ref('pane-1'),
        activeTabId,
        documentSessions,
        tabLifecycleById: ref({}),
        createTab: ({activate}) => {
            created += 1;
            const tab = {id: `tab-opened-${created}`};
            tabs.value = [...tabs.value, tab];
            if (activate) {
                activeTabId.value = tab.id;
            }
            return tab;
        },
        getTabById: (tabId) => tabs.value.find((tab) => tab.id === tabId) ?? null,
        removeTabFromState: (tabId) => {
            tabs.value = tabs.value.filter((tab) => tab.id !== tabId);
        },
        resolveTabForAction: () => null,
        handleCloseTab: vi.fn(),
        moveTabToNewWindow: vi.fn(),
        moveTabToWindow: vi.fn(),
        mergeWindowInto: vi.fn(),
    });
    // The tab's workspace mounts and opens the file the way a real one does:
    // its open claims the tab, records the file, then presents it.
    function mountWorkspace(tabId: string, presentation: Promise<TWorkspaceOpenFinish> = Promise.resolve({status: 'presented'})) {
        const session = documentSessions.getSession(tabId)!;
        session.attachWorkspace(
            tabId,
            createWorkspaceExposeFixture({
                handleOpenFileDirectWithPersist: async (path: TDocumentRef) => {
                    const opened = session.runOpen(
                        {
                            kind: 'open',
                            target: describeDocumentTarget(path),
                        },
                        async () => {
                            session.commitFile({originalPath: path});
                            return {presentation};
                        },
                    );
                    return didFinishOpen(opened);
                },
            }),
        );
    }
    function describeTabs() {
        return tabs.value.map((tab) => describeTabDocument(documentSessions.getSession(tab.id)!.snapshot.value).fileName);
    }
    return {
        describeTabs,
        documentSessions,
        mountWorkspace,
        routing,
        tabs,
    };
}

describe('routing the files the app was launched with', () => {
    afterEach(() => {
        Reflect.deleteProperty(globalThis, 'window');
    });

    it('ends the startup overlay when the shown DjVu presents its first view, not when it is selected', async () => {
        const startupWindow = new EventTarget();
        Reflect.set(globalThis, 'window', startupWindow);
        const reasons: unknown[] = [];
        startupWindow.addEventListener('evb:startup-open-visual-ready', (event) => {
            reasons.push((event as CustomEvent<{reason: string}>).detail.reason);
        });
        const {documentSessions, mountWorkspace, routing} = createRoutingToNewTab();
        const firstView = Promise.withResolvers<TWorkspaceOpenFinish>();

        const failedPaths = routing.beginOpenPathsInAppropriateTab([
            requireDocumentRef('/docs/alpha.pdf'),
            requireDocumentRef('/docs/beta.pdf'),
            requireDocumentRef('/docs/gamma.djvu'),
        ]);
        mountWorkspace('tab-new');
        mountWorkspace('tab-opened-1');
        // The shown tab's DjVu is selected and claimed before its view paints.
        mountWorkspace('tab-opened-2', firstView.promise);
        const phases = () =>
            ['tab-new', 'tab-opened-1', 'tab-opened-2'].map((tabId) => documentSessions.getSession(tabId)!.snapshot.value.phase);
        await vi.waitFor(() => expect(phases()).toEqual(['presented', 'presented', 'opening']));
        expect(reasons).toEqual([]);

        firstView.resolve({status: 'presented'});
        await expect(failedPaths).resolves.toEqual([]);
        await vi.waitFor(() => expect(reasons).toEqual(['first-view-presented']));
    });
});

describe('routing a document while the tab it picked is still mounting', () => {
    it('gives a second open its own tab, and both documents stay open', async () => {
        const {describeTabs, mountWorkspace, routing, tabs} = createRoutingToNewTab();

        const first = routing.openPathInAppropriateTab(requireDocumentRef('/docs/alpha.pdf'));
        const second = routing.openPathInAppropriateTab(requireDocumentRef('/docs/beta.pdf'));
        // The workspace chunk arrives for every tab waiting on it.
        for (const tab of tabs.value.slice(1)) {
            mountWorkspace(tab.id);
        }

        await expect(Promise.all([first, second])).resolves.toEqual([true, true]);
        expect(describeTabs()).toEqual([null, 'alpha.pdf', 'beta.pdf']);
    });

    it('leaves a new tab to the document that took it before the first open could start', async () => {
        const {describeTabs, documentSessions, mountWorkspace, routing} = createRoutingToNewTab();

        const opened = routing.handleOpenInNewTab(requireDocumentRef('/docs/alpha.pdf'));
        // Another owner opens a different file in the tab before it mounts.
        const session = documentSessions.getSession('tab-opened-1')!;
        const beta = requireDocumentRef('/docs/beta.pdf');
        await session.runOpen(
            {
                kind: 'open',
                target: describeDocumentTarget(beta),
            },
            async () => {
                session.commitFile({originalPath: beta});
                return {presentation: Promise.resolve({status: 'presented'})};
            },
        ).finished;
        mountWorkspace('tab-opened-1');

        await expect(opened).resolves.toBe(false);
        expect(describeTabs()).toEqual([null, null, 'beta.pdf']);
    });
});

describe('a document assigned to a hidden tab', () => {
    it("opens as the reader's open when the reader chose it, and as a restore when the session held it", async () => {
        const tabs = ref<ITab[]>([{id: 'tab-restored'}]);
        const activeTabId = ref<string | null>('tab-restored');
        const documentSessions = useWorkspaceDocumentSessions({
            activeTabId,
            tabs,
        });
        const routing = useAppShellWorkspaceRouting({
            activePaneId: ref('pane-1'),
            activeTabId,
            documentSessions,
            // Aggressive tab memory: a tab not in front mounts no workspace.
            tabLifecycleById: ref({
                'tab-background': {
                    tabId: 'tab-background',
                    temperature: 'cold',
                    viewerResidency: 'hibernated',
                    isReclaimCandidate: true,
                    shouldMountHost: false,
                },
            }),
            createTab: () => {
                const tab = {id: 'tab-background'};
                tabs.value = [...tabs.value, tab];
                return tab;
            },
            getTabById: (tabId) => tabs.value.find((tab) => tab.id === tabId) ?? null,
            removeTabFromState: (tabId) => {
                tabs.value = tabs.value.filter((tab) => tab.id !== tabId);
            },
            resolveTabForAction: () => null,
            handleCloseTab: vi.fn(),
            moveTabToNewWindow: vi.fn(),
            moveTabToWindow: vi.fn(),
            mergeWindowInto: vi.fn(),
        });
        documentSessions.assignDocument('tab-restored', {
            fileName: 'restored.pdf',
            originalPath: requireDocumentRef('/docs/restored.pdf'),
            isDirty: false,
            isDjvu: false,
        });

        const chosenPath = requireDocumentRef('/docs/chosen.pdf');
        await expect(routing.handleOpenInNewTab(chosenPath, undefined, {activate: false})).resolves.toBe(true);

        const chosen = documentSessions.getSession('tab-background')!;
        expect(chosen.snapshot.value.identity.originalPath).toBe(chosenPath);
        expect(chosen.isDeferredReaderOpen()).toBe(true);
        expect(documentSessions.getSession('tab-restored')!.isDeferredReaderOpen()).toBe(false);
        // Once its tab claims the open, a later reload of that tab is a restore.
        chosen.claimOpen({
            kind: 'restore',
            target: describeDocumentTarget(chosenPath),
        });
        expect(chosen.isDeferredReaderOpen()).toBe(false);
    });

    it('registers sessions synchronously on tab admission so activeDocumentSession stays a pure lookup', () => {
        const tabs = ref<ITab[]>([{id: 'tab-1'}]);
        const activeTabId = ref<string | null>('tab-1');
        const documentSessions = useWorkspaceDocumentSessions({
            activeTabId,
            tabs,
        });

        const sessionsMapChanges = vi.fn();
        watch(documentSessions.documentSessionsByTabId, sessionsMapChanges, {flush: 'sync'});

        // Same-tick open: adding a tab and activating it registers the session during tab admission.
        tabs.value = [...tabs.value, {id: 'tab-2'}];
        expect(sessionsMapChanges).toHaveBeenCalledTimes(1);

        activeTabId.value = 'tab-2';
        expect(documentSessions.activeDocumentSession.value).toBe(documentSessions.getSession('tab-2'));
        expect(documentSessions.activeDocumentView.value).toBe(documentSessions.getView('tab-2'));
        // Reading the computed getters must not trigger any reactive mutation on the session registry.
        expect(sessionsMapChanges).toHaveBeenCalledTimes(1);

        // Same-tick restore: assignDocument before tab admission is consumed synchronously on admission.
        const restoredPath = requireDocumentRef('/docs/same-tick-restored.pdf');
        documentSessions.assignDocument('tab-restored-sync', {
            fileName: 'same-tick-restored.pdf',
            originalPath: restoredPath,
            isDirty: false,
            isDjvu: false,
        });
        tabs.value = [...tabs.value, {id: 'tab-restored-sync'}];
        expect(sessionsMapChanges).toHaveBeenCalledTimes(2);
        activeTabId.value = 'tab-restored-sync';
        expect(documentSessions.activeDocumentSession.value?.snapshot.value.identity.originalPath).toBe(restoredPath);
        expect(sessionsMapChanges).toHaveBeenCalledTimes(2);

        // Unknown activeTabId returns null purely without mutating the registry.
        activeTabId.value = 'tab-unadmitted';
        expect(documentSessions.activeDocumentSession.value).toBeNull();
        expect(documentSessions.activeDocumentView.value).toBeNull();
        expect(sessionsMapChanges).toHaveBeenCalledTimes(2);
    });

    it('cleans up browser DjVu sources on close, cold close, replacement, and failed open without breaking inactive tabs', async () => {
        const cleanupFile = vi.fn().mockResolvedValue(undefined);
        const electronApi = createElectronPlatformApiFixture({
            documentWorkingCopy: {cleanupFile},
        });
        const previousWindow = (globalThis as {window?: unknown}).window;
        vi.stubGlobal('window', {electronAPI: electronApi});

        try {
            const djvuA = requireDocumentRef('browser://documents/book-a.djvu');
            const djvuB = requireDocumentRef('browser://documents/book-b.djvu');
            const pdfNext = requireDocumentRef('browser://documents/next.pdf');
            const desktopDjvu = requireDocumentRef('/docs/desktop.djvu');
            const tabs = ref<ITab[]>([{id: 'tab-1'}, {id: 'tab-2'}]);
            const sessions = useWorkspaceDocumentSessions({
                activeTabId: ref('tab-1'),
                tabs,
            });
            const session1 = sessions.getSession('tab-1')!;
            const session2 = sessions.getSession('tab-2')!;

            // Mount tab-1 with browser DjVu A, then detach its workspace (Aggressive tab policy): source stays alive.
            const workspace1 = createWorkspaceExposeFixture();
            session1.attachWorkspace('tab-1', workspace1);
            session1.assign({fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true});
            session1.detachWorkspace('tab-1', workspace1);
            expect(cleanupFile).not.toHaveBeenCalled();

            // A second tab holds the same DjVu A while cold; closing tab-1 must keep DjVu A alive.
            session2.assign({fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true});
            await expect(session1.close({})).resolves.toBe(true);
            expect(cleanupFile).not.toHaveBeenCalled();

            // Closing the last cold (unmounted) tab holding DjVu A cleans up its browser source.
            await expect(session2.close({})).resolves.toBe(true);
            expect(cleanupFile).toHaveBeenCalledTimes(1);
            expect(cleanupFile).toHaveBeenCalledWith(djvuA);
            cleanupFile.mockClear();

            // Replacing DjVu B with a PDF in the same tab cleans up DjVu B.
            session1.assign({fileName: 'book-b.djvu', originalPath: djvuB, isDirty: false, isDjvu: true});
            session1.commitFile({originalPath: pdfNext, isDjvu: false});
            expect(cleanupFile).toHaveBeenCalledTimes(1);
            expect(cleanupFile).toHaveBeenCalledWith(djvuB);
            cleanupFile.mockClear();

            // Mounted close runs cleanupFile only after handleCloseFileFromUi finishes, and transfer close preserves it.
            const order: string[] = [];
            cleanupFile.mockImplementationOnce(async () => {
                order.push('cleanup');
            });
            const mountedWorkspace = createWorkspaceExposeFixture({
                handleCloseFileFromUi: async (closeOptions) => {
                    await closeOptions?.onCloseCommit?.();
                    order.push('close-file-done');
                    return true;
                },
            });
            session1.attachWorkspace('tab-1', mountedWorkspace);
            session1.assign({fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true});
            await expect(session1.close({})).resolves.toBe(true);
            expect(order).toEqual(['close-file-done', 'cleanup']);
            cleanupFile.mockClear();

            // Transfer close (ownership set) does not delete the browser DjVu source.
            session1.assign({fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true});
            await session1.operationLease.runExclusive('tab-transfer', async (ownership) => {
                await expect(session1.close({ownership})).resolves.toBe(true);
            });
            expect(cleanupFile).not.toHaveBeenCalled();

            // Failed open of an unheld browser DjVu cleans it up, while desktop DjVu paths are untouched.
            const failedTx = session1.claimOpen({
                kind: 'open',
                target: {fileName: 'broken.djvu', originalPath: djvuB, isDjvu: true},
            });
            expect(failedTx).toBeTruthy();
            session1.markFailed({message: 'Invalid DjVu', failure: null});
            expect(cleanupFile).toHaveBeenCalledTimes(1);
            expect(cleanupFile).toHaveBeenCalledWith(djvuB);
            cleanupFile.mockClear();

            session1.assign({fileName: 'desktop.djvu', originalPath: desktopDjvu, isDirty: false, isDjvu: true});
            await expect(session1.close({})).resolves.toBe(true);
            expect(cleanupFile).not.toHaveBeenCalled();

            // Direct tab disposal without close() also releases an unheld browser DjVu source.
            session2.assign({fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true});
            tabs.value = [{id: 'tab-1'}];
            expect(cleanupFile).toHaveBeenCalledTimes(1);
            expect(cleanupFile).toHaveBeenCalledWith(djvuA);
            cleanupFile.mockClear();

            // Linked-view detach handoff keeps a browser DjVu source alive while the shared controller
            // cancels its transaction, keeps it when the detached session claims it, and cleans up if abandoned.
            tabs.value = [{id: 'tab-1'}, {id: 'tab-2'}];
            const sharedSession = sessions.getSession('tab-1')!;
            sharedSession.assign({fileName: 'shared.pdf', originalPath: pdfNext, isDirty: false, isDjvu: false});
            expect(sessions.linkView('tab-1', 'tab-2')).toBe(true);

            const releaseSuccessHandoff = sessions.retainDjvuSource(djvuA);
            sharedSession.claimOpen({
                kind: 'open',
                target: {fileName: 'book-a.djvu', originalPath: djvuA, isDjvu: true},
            });
            sharedSession.markFailed(null);
            expect(cleanupFile).not.toHaveBeenCalled();

            expect(sessions.detachView('tab-2')).toBe(true);
            sessions.getSession('tab-2')!.assign({fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true});
            releaseSuccessHandoff();
            expect(cleanupFile).not.toHaveBeenCalled();

            // If the handoff fails before any session claims the DjVu ref, releasing the pin cleans it up.
            const releaseFailedHandoff = sessions.retainDjvuSource(djvuB);
            sharedSession.claimOpen({
                kind: 'open',
                target: {fileName: 'book-b.djvu', originalPath: djvuB, isDjvu: true},
            });
            sharedSession.markFailed(null);
            expect(cleanupFile).not.toHaveBeenCalled();
            releaseFailedHandoff();
            expect(cleanupFile).toHaveBeenCalledTimes(1);
            expect(cleanupFile).toHaveBeenCalledWith(djvuB);
            cleanupFile.mockClear();

            // A superseded DjVu open that settles after the tab moved on releases its source only when unheld.
            sessions.getSession('tab-2')!.releaseUnheldDjvuSource(djvuA);
            expect(cleanupFile).not.toHaveBeenCalled();
            sessions.getSession('tab-2')!.releaseUnheldDjvuSource(djvuB);
            expect(cleanupFile).toHaveBeenCalledTimes(1);
            expect(cleanupFile).toHaveBeenCalledWith(djvuB);
        } finally {
            if (previousWindow === undefined) {
                Reflect.deleteProperty(globalThis, 'window');
            } else {
                vi.stubGlobal('window', previousWindow);
            }
        }
    });
});
