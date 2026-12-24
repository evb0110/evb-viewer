import { afterEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type IDocumentRevisionChangedEvent } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import type { ITab } from '@app/types/tabs';
import { didFinishOpen, type TWorkspaceOpenFinish } from '@app/types/documentOpenOutcome';
import { createDefaultWorkspaceToolbarSnapshot, type IWorkspaceExpose } from '@app/types/workspaceExpose';
import { createTabViewSessionState } from '@app/modules/workspace-shell/tabs/createTabViewSessionState';
import {
    createWorkspaceDocumentController,
    describeTabDocument,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { useWorkspaceDocumentSessions } from '@app/modules/workspace-shell/document-sessions/useWorkspaceDocumentSessions';
import { describeDocumentTarget } from '@app/modules/workspace-shell/document-sessions/describeDocumentTarget';
import { useAppShellWorkspaceRouting } from '@app/modules/workspace-shell/composables/useAppShellWorkspaceRouting';
import { createWorkspaceExposeFixture } from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import { readToastDescription } from '@tests/helpers/toastDescription';

describe('workspace document controller views', () => {
    it('ends an open as failed and gives the tab back when its presentation rejects', async () => {
        const controller = createWorkspaceDocumentController({ tabId: 'tab-1' });
        const opened = controller.runOpen(
            {
                kind: 'open',
                target: {
                    fileName: 'broken.pdf',
                    originalPath: requireDocumentRef('/docs/broken.pdf'),
                },
            },
            async () => ({ presentation: Promise.reject(new Error('The renderer receipt failed.')) }),
        );

        await expect(opened.finished).resolves.toEqual({
            status: 'failed',
            failure: null,
        });
        expect(controller.snapshot.value.activeTransaction).toBeNull();
        expect(controller.snapshot.value.phase).toBe('empty');
    });

    it('refuses a superseded claim even when a newer open has the same source', async () => {
        const controller = createWorkspaceDocumentController({ tabId: 'tab-1' });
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
                return { presentation: Promise.resolve({ status: 'presented' }) };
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
                    return { presentation: Promise.resolve({ status: 'presented' }) };
                },
            ).finished,
        ).resolves.toEqual({ status: 'superseded' });
        expect(controller.snapshot.value.identity.fileName).toBe('same.pdf');
        expect(controller.snapshot.value.identity.documentInstanceId).toBe(instance);
        expect(controller.snapshot.value.phase).toBe('presented');
    });

    it.each(['save-as', 'conversion'])('keeps the admitted lifetime when %s adopts a new path and revision', (operation) => {
        const controller = createWorkspaceDocumentController({ tabId: 'tab-1' });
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
            revisionInfo: { token: 'saved-revision-2' },
        });
    });

    it.each(['/docs/source.pdf', '/docs/replacement.pdf'])(
        'rejects the old target when a fresh open adopts %s before presentation',
        async (path) => {
            const controller = createWorkspaceDocumentController({ tabId: 'tab-1' });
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
            const presented = Promise.withResolvers<{ status: 'presented' }>();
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
                async () => ({ presentation: presented.promise }),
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
            presented.resolve({ status: 'presented' });
            await opened.finished;
            expect(controller.snapshot.value.phase).toBe('presented');
            expect(controller.validateCommandTarget(oldTarget).ok).toBe(false);
        },
    );

    it('resumes the retained checkpoint lifetime through working-copy restore and presentation', async () => {
        const controller = createWorkspaceDocumentController({ tabId: 'tab-1' });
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
        const presented = Promise.withResolvers<{ status: 'presented' }>();
        const restored = controller.runOpen(
            {
                kind: 'restore',
                target: { originalPath: sourcePath },
            },
            async () => ({ presentation: presented.promise }),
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
        presented.resolve({ status: 'presented' });
        await restored.finished;
        expect(controller.snapshot.value.identity.documentSessionKey).toBe(admitted.documentSessionKey);
        expect(controller.snapshot.value.identity.documentInstanceId).toBe(admitted.documentInstanceId);
        expect(controller.snapshot.value.recoveryWorkingCopyPath).toBeNull();
        expect(controller.snapshot.value.dirty).toBe(true);
    });
});

const toastAdd = vi.fn();
vi.stubGlobal('useToast', () => ({ add: toastAdd }));

afterEach(() => {
    toastAdd.mockClear();
});

const receipt = {
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'RENDERER_PDF_DOCUMENT_LOAD_FAILED',
    occurredAt: requireEpochMs(1_790_000_000_000),
    severity: 'error',
} as IFailureReceipt;

function createSessions() {
    const tabs = ref<ITab[]>([{ id: 'tab-1' }]);
    const sessions = useWorkspaceDocumentSessions({
        activeTabId: ref('tab-1'),
        tabs,
    });
    return {
        session: sessions.getSession('tab-1')!,
        tabs,
    };
}

function openThatFails(failure: IFailureReceipt | null) {
    const { session, tabs } = createSessions();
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
        const { opened, tabs } = openThatFails(receipt);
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
});

// The shell's tabs and the real document controllers, with a New Tab that is
// active and whose workspace chunk has not arrived yet.
function createRoutingToNewTab() {
    const tabs = ref<ITab[]>([{ id: 'tab-start' }, { id: 'tab-new' }]);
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
        createTab: ({ activate }) => {
            created += 1;
            const tab = { id: `tab-opened-${created}` };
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
    function mountWorkspace(
        tabId: string,
        presentation: Promise<TWorkspaceOpenFinish> = Promise.resolve({ status: 'presented' }),
        overrides: Partial<IWorkspaceExpose> = {},
    ) {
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
                            session.commitFile({ originalPath: path });
                            return { presentation };
                        },
                    );
                    return didFinishOpen(opened);
                },
                ...overrides,
            }),
        );
    }
    function describeTabs() {
        return tabs.value.map((tab) => describeTabDocument(documentSessions.getSession(tab.id)!.snapshot.value).fileName);
    }
    return {
        activeTabId,
        describeTabs,
        documentSessions,
        mountWorkspace,
        routing,
        tabs,
    };
}

describe('routing a document while the tab it picked is still mounting', () => {
    it.each(['active', 'other-focused', 'closed', 'rebound'] as const)(
        'retries Save As in the reopened workspace only (%s)',
        async (outcome) => {
            const { activeTabId, mountWorkspace, routing, tabs } = createRoutingToNewTab();
            const source = requireDocumentRef('browser://documents/first/old.pdf');
            const alias = requireDocumentRef('browser://documents/first/new.pdf');
            const other = requireDocumentRef('browser://documents/second/old.pdf');
            const presentation = Promise.withResolvers<TWorkspaceOpenFinish>();
            const copies: string[] = [];
            let displayed = alias;
            mountWorkspace('tab-new', presentation.promise, {
                getWorkspaceDocumentRefs: () => ({ sourceRef: displayed, workingCopyRef: null, requiresSaveAsOnFirstSave: false }),
                handleSaveAs: async () => {
                    copies.push(displayed);
                    return true;
                },
            });
            const retry = routing.openPathInAppropriateTab(source, 'save-as');
            if (outcome !== 'active') {
                activeTabId.value = 'tab-start';
            }
            if (outcome === 'closed') {
                tabs.value = tabs.value.filter((tab) => tab.id !== 'tab-new');
            }
            if (outcome === 'rebound') {
                displayed = other;
            }
            presentation.resolve({ status: 'presented' });
            await retry;
            expect(copies).toEqual(outcome === 'closed' || outcome === 'rebound' ? [] : [alias]);
        },
    );

    it('gives a second open its own tab, and both documents stay open', async () => {
        const { describeTabs, mountWorkspace, routing, tabs } = createRoutingToNewTab();

        const first = routing.openPathInAppropriateTab(requireDocumentRef('/docs/alpha.pdf'));
        const second = routing.openPathInAppropriateTab(requireDocumentRef('/docs/beta.pdf'));
        // The workspace chunk arrives for every tab waiting on it.
        for (const tab of tabs.value.slice(1)) {
            mountWorkspace(tab.id);
        }

        await expect(Promise.all([first, second])).resolves.toEqual([true, true]);
        expect(describeTabs()).toEqual([null, 'alpha.pdf', 'beta.pdf']);
    });
});

describe('a document assigned to a hidden tab', () => {
    it("opens as the reader's open when the reader chose it, and as a restore when the session held it", async () => {
        const tabs = ref<ITab[]>([{ id: 'tab-restored' }]);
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
                    shouldMountHost: false,
                },
            }),
            createTab: () => {
                const tab = { id: 'tab-background' };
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
        await expect(routing.handleOpenInNewTab(chosenPath, undefined, { activate: false })).resolves.toBe(true);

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

    it('cleans up browser DjVu sources on close, cold close, replacement, and failed open without breaking inactive tabs', async () => {
        const cleanupFile = vi.fn().mockResolvedValue(undefined);
        const electronApi = createElectronPlatformApiFixture({
            documentWorkingCopy: { cleanupFile },
        });
        const previousWindow = (globalThis as { window?: unknown }).window;
        vi.stubGlobal('window', { electronAPI: electronApi });

        try {
            const djvuA = requireDocumentRef('browser://documents/book-a.djvu');
            const djvuB = requireDocumentRef('browser://documents/book-b.djvu');
            const pdfNext = requireDocumentRef('browser://documents/next.pdf');
            const desktopDjvu = requireDocumentRef('/docs/desktop.djvu');
            const tabs = ref<ITab[]>([{ id: 'tab-1' }, { id: 'tab-2' }]);
            const sessions = useWorkspaceDocumentSessions({
                activeTabId: ref('tab-1'),
                tabs,
            });
            const session1 = sessions.getSession('tab-1')!;
            const session2 = sessions.getSession('tab-2')!;

            // Mount tab-1 with browser DjVu A, then detach its workspace (Aggressive tab policy): source stays alive.
            const workspace1 = createWorkspaceExposeFixture();
            session1.attachWorkspace('tab-1', workspace1);
            session1.assign({ fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true });
            session1.detachWorkspace('tab-1', workspace1);
            expect(cleanupFile).not.toHaveBeenCalled();

            // A second tab holds the same DjVu A while cold; closing tab-1 must keep DjVu A alive.
            session2.assign({ fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true });
            await expect(session1.close({})).resolves.toBe(true);
            expect(cleanupFile).not.toHaveBeenCalled();

            // Closing the last cold (unmounted) tab holding DjVu A cleans up its browser source.
            await expect(session2.close({})).resolves.toBe(true);
            expect(cleanupFile).toHaveBeenCalledTimes(1);
            expect(cleanupFile).toHaveBeenCalledWith(djvuA);
            cleanupFile.mockClear();

            // Replacing DjVu B with a PDF in the same tab cleans up DjVu B.
            session1.assign({ fileName: 'book-b.djvu', originalPath: djvuB, isDirty: false, isDjvu: true });
            session1.commitFile({ originalPath: pdfNext, isDjvu: false });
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
            session1.assign({ fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true });
            await expect(session1.close({})).resolves.toBe(true);
            expect(order).toEqual(['close-file-done', 'cleanup']);
            cleanupFile.mockClear();

            // Transfer close (ownership set) does not delete the browser DjVu source.
            session1.assign({ fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true });
            await session1.operationLease.runExclusive('tab-transfer', async (ownership) => {
                await expect(session1.close({ ownership })).resolves.toBe(true);
            });
            expect(cleanupFile).not.toHaveBeenCalled();

            // Failed open of an unheld browser DjVu cleans it up, while desktop DjVu paths are untouched.
            const failedTx = session1.claimOpen({
                kind: 'open',
                target: { fileName: 'broken.djvu', originalPath: djvuB, isDjvu: true },
            });
            expect(failedTx).toBeTruthy();
            session1.markFailed({ message: 'Invalid DjVu', failure: null });
            expect(cleanupFile).toHaveBeenCalledTimes(1);
            expect(cleanupFile).toHaveBeenCalledWith(djvuB);
            cleanupFile.mockClear();

            session1.assign({ fileName: 'desktop.djvu', originalPath: desktopDjvu, isDirty: false, isDjvu: true });
            await expect(session1.close({})).resolves.toBe(true);
            expect(cleanupFile).not.toHaveBeenCalled();

            // Direct tab disposal without close() also releases an unheld browser DjVu source.
            session2.assign({ fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true });
            tabs.value = [{ id: 'tab-1' }];
            expect(cleanupFile).toHaveBeenCalledTimes(1);
            expect(cleanupFile).toHaveBeenCalledWith(djvuA);
            cleanupFile.mockClear();

            // Linked-view detach handoff keeps a browser DjVu source alive while the shared controller
            // cancels its transaction, keeps it when the detached session claims it, and cleans up if abandoned.
            tabs.value = [{ id: 'tab-1' }, { id: 'tab-2' }];
            const sharedSession = sessions.getSession('tab-1')!;
            sharedSession.assign({ fileName: 'shared.pdf', originalPath: pdfNext, isDirty: false, isDjvu: false });
            expect(sessions.linkView('tab-1', 'tab-2')).toBe(true);

            const releaseSuccessHandoff = sessions.retainDjvuSource(djvuA);
            sharedSession.claimOpen({
                kind: 'open',
                target: { fileName: 'book-a.djvu', originalPath: djvuA, isDjvu: true },
            });
            sharedSession.markFailed(null);
            expect(cleanupFile).not.toHaveBeenCalled();

            expect(sessions.detachView('tab-2')).toBe(true);
            sessions.getSession('tab-2')!.assign({ fileName: 'book-a.djvu', originalPath: djvuA, isDirty: false, isDjvu: true });
            releaseSuccessHandoff();
            expect(cleanupFile).not.toHaveBeenCalled();

            // If the handoff fails before any session claims the DjVu ref, releasing the pin cleans it up.
            const releaseFailedHandoff = sessions.retainDjvuSource(djvuB);
            sharedSession.claimOpen({
                kind: 'open',
                target: { fileName: 'book-b.djvu', originalPath: djvuB, isDjvu: true },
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

describe('linked views of one document', () => {
    const working = requireDocumentRef('/working/linked.pdf');
    const revision = (token: string, contentRevision: number) => ({
        version: 1 as const,
        token: requireDocumentRevisionToken(token),
        documentRef: working,
        authority: 'electron-working-copy' as const,
        contentRevision,
        mintedAt: requireEpochMs(1_790_000_000_000 + contentRevision),
    });

    function createLinkedDocument() {
        const controller = createWorkspaceDocumentController({ tabId: 'left' });
        const restoredToolbar = {
            ...createDefaultWorkspaceToolbarSnapshot(),
            canSave: true,
            canUndo: true,
        };
        controller.addView('right', {
            toolbarSnapshot: restoredToolbar,
            viewState: createTabViewSessionState(restoredToolbar),
        });
        const authored = ref('clean');
        const edit = ref({
            canSave: false,
            canUndo: false,
            canRedo: false,
            isMutationLocked: false,
            isSaving: false,
            isSavingAs: false,
            isAnySaving: false,
            isHistoryBusy: false,
        });
        controller.bindMutationFrontier({
            read: () => authored.value,
            isDirty: () => authored.value !== 'clean',
            edit: () => edit.value,
            prepare: async () => {},
            close: async () => {},
        });
        const views = ['left', 'right'].map((tabId) => controller.getView(tabId)!);
        return { controller, authored, edit, views };
    }

    it('shows every view the edit state of the loaded document, mounted or not', () => {
        const { controller, authored, edit, views } = createLinkedDocument();
        const [left, right] = views;
        // Until the document loads, the restored view keeps the toolbar its checkpoint held.
        expect(right!.toolbarSnapshot.value).toMatchObject({ canSave: true, canUndo: true });

        controller.commitFile({
            originalPath: requireDocumentRef('/docs/linked.pdf'),
            workingCopyPath: working,
            revisionInfo: revision('r1', 1),
        });
        expect(views.map((view) => view.toolbarSnapshot.value.canUndo)).toEqual([false, false]);

        controller.attachWorkspace('left', createWorkspaceExposeFixture());
        authored.value = 'edited';
        edit.value = { ...edit.value, canSave: true, canUndo: true };
        expect(controller.snapshot.value.dirty).toBe(true);
        expect(left!.toolbarSnapshot.value).toMatchObject({ canSave: true, canUndo: true });
        expect(right!.mountedWorkspace.value).toBeNull();
        expect(right!.toolbarSnapshot.value).toMatchObject({ canSave: true, canUndo: true });

        edit.value = { ...edit.value, isAnySaving: true, isHistoryBusy: true };
        expect(views.map((view) => [view.toolbarSnapshot.value.isAnySaving, view.toolbarSnapshot.value.isHistoryBusy])).toEqual([
            [true, true],
            [true, true],
        ]);
    });

    it('holds one revision: a page result and its change event move the frontier once', async () => {
        const { controller, authored } = createLinkedDocument();
        controller.commitFile({
            originalPath: requireDocumentRef('/docs/linked.pdf'),
            workingCopyPath: working,
            revisionInfo: revision('r1', 1),
            sourceSha256: 'sha-r1',
        });
        const leftTarget = controller.createCommandTarget('left');
        const frontier = controller.readMutationFrontier();

        // The page operation adopts the revision its result names.
        controller.commitFile({ revisionInfo: revision('r2', 2) });
        const afterPageOperation = controller.snapshot.value.sessionRevision;
        const rightTarget = controller.createCommandTarget('right');
        expect(controller.validateCommandTarget(leftTarget)).toEqual({ ok: false, reason: 'document-revision-token-mismatch' });
        expect(rightTarget).toMatchObject({ documentRevisionToken: 'r2', sessionRevision: afterPageOperation });
        expect(controller.file.value.sourceSha256).toBeNull();
        const pageFrontier = controller.readMutationFrontier();
        expect(pageFrontier).not.toBe(frontier);

        // The working copy's change event names the same revision.
        const changeEvent: IDocumentRevisionChangedEvent = {
            ...revision('r2', 2),
            previousToken: requireDocumentRevisionToken('r1'),
            reason: 'page-ops',
        };
        controller.commitFile({ revisionInfo: changeEvent });
        expect(controller.snapshot.value.sessionRevision).toBe(afterPageOperation);
        expect(controller.validateCommandTarget(rightTarget)).toEqual({ ok: true });
        expect(controller.validateCommandTarget(controller.createCommandTarget('left'))).toEqual({ ok: true });
        expect(controller.readMutationFrontier()).toBe(pageFrontier);

        // Authored edits and running operations move the frontier without a new revision.
        authored.value = 'edited';
        const edited = controller.readMutationFrontier();
        expect(edited).not.toBe(pageFrontier);
        let running: string | null = null;
        await controller.operationLease.runExclusive('history', async () => {
            running = controller.readMutationFrontier();
        });
        expect(running).not.toBe(edited);
        expect(controller.readMutationFrontier()).toBe(edited);
    });

    it('routes fallback toolbar open to a fresh tab when the active Start tab becomes busy while awaiting mount', async () => {
        const tabs = ref<ITab[]>([{ id: 'tab-combine' }]);
        const activeTabId = ref<string | null>('tab-combine');
        const busyTabs = new Set<string>();
        const documentSessions = useWorkspaceDocumentSessions({
            activeTabId,
            tabs,
        });
        const activeOpenFile = vi.fn(async () => true);
        const fallbackOpenFile = vi.fn(async () => true);
        const activeWorkspace = createWorkspaceExposeFixture({ handleOpenFileFromUi: activeOpenFile });
        const fallbackWorkspace = createWorkspaceExposeFixture({ handleOpenFileFromUi: fallbackOpenFile });

        const routing = useAppShellWorkspaceRouting({
            activePaneId: ref('pane-1'),
            activeTabId,
            documentSessions,
            tabLifecycleById: ref({}),
            createTab: ({ activate }) => {
                const tab = { id: 'tab-fresh' };
                tabs.value = [...tabs.value, tab];
                if (activate) {
                    activeTabId.value = tab.id;
                }
                documentSessions.getSession(tab.id)?.attachWorkspace(tab.id, fallbackWorkspace);
                return tab;
            },
            getTabById: (tabId) => tabs.value.find((tab) => tab.id === tabId) ?? null,
            isTabStartBusy: (tabId) => busyTabs.has(tabId),
            removeTabFromState: (tabId) => {
                tabs.value = tabs.value.filter((tab) => tab.id !== tabId);
            },
            resolveTabForAction: () => null,
            handleCloseTab: vi.fn(),
            moveTabToNewWindow: vi.fn(),
            moveTabToWindow: vi.fn(),
            mergeWindowInto: vi.fn(),
        });

        const pendingOpen = routing.handleFallbackToolbarOpenFile();
        // Tab becomes busy (e.g. Combine starts) before the initial view finishes mounting.
        busyTabs.add('tab-combine');
        documentSessions.getSession('tab-combine')?.attachWorkspace('tab-combine', activeWorkspace);
        await pendingOpen;

        expect(activeOpenFile).not.toHaveBeenCalled();
        expect(fallbackOpenFile).toHaveBeenCalledTimes(1);
        expect(tabs.value.map((tab) => tab.id)).toEqual(['tab-combine', 'tab-fresh']);
    });
});
