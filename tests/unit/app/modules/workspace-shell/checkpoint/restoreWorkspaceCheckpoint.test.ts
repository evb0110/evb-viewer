import { nextTick, ref } from 'vue';
import { describe, expect, it, vi } from 'vitest';
import type { IWorkspaceCheckpoint } from '@contracts/workspaceCheckpoint';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requirePaneId } from '@contracts/editorPanes';
import { requireTabId } from '@contracts/windowTabs';
import { requireEpochMs } from '@contracts/timestamps';
import type { ITab } from '@app/types/tabs';
import { useWorkspaceDocumentSessions } from '@app/modules/workspace-shell/document-sessions/useWorkspaceDocumentSessions';
import { restoreWorkspaceCheckpoint } from '@app/modules/workspace-shell/checkpoint/restoreWorkspaceCheckpoint';
import { cast } from '@tests/helpers/cast';
import { createWorkspaceExposeFixture } from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';

const originalPath = requireDocumentRef('/documents/shared.pdf');
const workingCopyRef = requireDocumentRef('/managed/working.pdf');

function checkpointTab(
    tabId: string,
    paneId: string,
    place: {
        currentPage: number;
        zoom: number;
        zoomMode: 'custom' | 'fit-width';
    },
) {
    return {
        tabId: requireTabId(tabId),
        paneId: requirePaneId(paneId),
        fileName: 'shared.pdf',
        sourceRef: originalPath,
        workingCopyRef,
        isDirty: false,
        isDjvu: false,
        continuousScroll: true,
        viewMode: 'single' as const,
        viewRotation: 0 as const,
        ...place,
    };
}

vi.stubGlobal('useToast', () => ({ add: vi.fn() }));

describe('restoreWorkspaceCheckpoint', () => {
    it('restores hidden linked and clean tabs at their own page, zoom and layout before they mount', async () => {
        const tabs = ref<ITab[]>([]);
        const documentSessions = useWorkspaceDocumentSessions({
            activeTabId: ref(null),
            tabs,
        });
        // The right pane shows another tab, so the linked tab is hidden and mounts nothing.
        const checkpoint = cast<IWorkspaceCheckpoint>({
            version: 1,
            capturedAt: requireEpochMs(1),
            activePaneId: requirePaneId('pane-1'),
            activeTabId: requireTabId('tab-1'),
            layout: null,
            panes: [
                {
                    paneId: requirePaneId('pane-1'),
                    tabIds: [requireTabId('tab-1'), requireTabId('tab-4')],
                    activeTabId: requireTabId('tab-1'),
                },
                {
                    paneId: requirePaneId('pane-2'),
                    tabIds: [requireTabId('tab-2'), requireTabId('tab-3')],
                    activeTabId: requireTabId('tab-3'),
                },
            ],
            tabs: [
                checkpointTab('tab-1', 'pane-1', {
                    currentPage: 2,
                    zoom: 1,
                    zoomMode: 'fit-width',
                }),
                checkpointTab('tab-2', 'pane-2', {
                    currentPage: 5,
                    zoom: 1.5,
                    zoomMode: 'custom',
                }),
                {
                    ...checkpointTab('tab-3', 'pane-2', {
                        currentPage: 1,
                        zoom: 1,
                        zoomMode: 'fit-width',
                    }),
                    sourceRef: requireDocumentRef('/documents/other.pdf'),
                    workingCopyRef: requireDocumentRef('/managed/other.pdf'),
                },
                // An ordinary clean tab behind tab-1: it opens only when shown.
                {
                    ...checkpointTab('tab-4', 'pane-1', {
                        currentPage: 7,
                        zoom: 2,
                        zoomMode: 'custom',
                    }),
                    viewMode: 'facing' as const,
                    continuousScroll: false,
                    sourceRef: requireDocumentRef('/documents/hidden.pdf'),
                    workingCopyRef: requireDocumentRef('/managed/hidden.pdf'),
                },
            ],
        });

        const restoring = restoreWorkspaceCheckpoint(checkpoint, {
            activeTabId: ref(null),
            documentSessions,
            restoreGraph: () => {
                tabs.value = [{ id: 'tab-1' }, { id: 'tab-2' }, { id: 'tab-3' }, { id: 'tab-4' }];
            },
            activateTab: () => {},
        });
        await nextTick();
        const document = documentSessions.getSession('tab-1')!;
        document.attachWorkspace(
            'tab-1',
            createWorkspaceExposeFixture({
                waitForDocumentOpenSettled: async () => {
                    await document.runOpen(
                        {
                            kind: 'open',
                            target: {
                                fileName: 'shared.pdf',
                                originalPath,
                            },
                        },
                        async () => {
                            document.commitFile({
                                originalPath,
                                isDjvu: false,
                                revisionInfo: {
                                    version: 1,
                                    token: requireDocumentRevisionToken('revision-1'),
                                    documentRef: workingCopyRef,
                                    authority: 'browser-document-store',
                                    contentRevision: 1,
                                    mintedAt: requireEpochMs(1),
                                },
                            });
                            return { presentation: Promise.resolve({ status: 'presented' }) };
                        },
                    ).finished;
                },
            }),
        );
        documentSessions.getSession('tab-3')!.attachWorkspace('tab-3', createWorkspaceExposeFixture());
        await restoring;

        expect(documentSessions.getSession('tab-2')).toBe(document);
        const hiddenView = documentSessions.getView('tab-2')!;
        expect(hiddenView.mountedWorkspace.value).toBeNull();
        expect(hiddenView.viewState.value).toMatchObject({
            currentPage: 5,
            zoom: 1.5,
            zoomMode: 'custom',
        });

        // The hidden clean tab mounts nothing yet, but keeps its own place, so
        // its first open starts there rather than at the defaults.
        const hiddenPrimary = documentSessions.getView('tab-4')!;
        expect(hiddenPrimary.mountedWorkspace.value).toBeNull();
        expect(hiddenPrimary.restored).toBe(true);
        expect(hiddenPrimary.viewState.value).toMatchObject({
            currentPage: 7,
            zoom: 2,
            zoomMode: 'custom',
            viewMode: 'facing',
            continuousScroll: false,
        });
    });

    it.each([true, false, undefined])('preserves protection (%s) and Save As on a restored signed, repaired PDF', async (wasEncrypted) => {
        const tabs = ref<ITab[]>([]);
        const documentSessions = useWorkspaceDocumentSessions({
            activeTabId: ref(null),
            tabs,
        });
        const signedOriginal = requireDocumentRef('/documents/signed-repaired.pdf');
        const signedWorking = requireDocumentRef('/managed/signed-repaired-working.pdf');
        const checkpoint = cast<IWorkspaceCheckpoint>({
            version: 1,
            capturedAt: requireEpochMs(1),
            activePaneId: requirePaneId('pane-1'),
            activeTabId: requireTabId('tab-1'),
            layout: null,
            panes: [
                {
                    paneId: requirePaneId('pane-1'),
                    tabIds: [requireTabId('tab-1')],
                    activeTabId: requireTabId('tab-1'),
                },
            ],
            tabs: [
                {
                    ...checkpointTab('tab-1', 'pane-1', {
                        currentPage: 1,
                        zoom: 1,
                        zoomMode: 'fit-width',
                    }),
                    fileName: 'signed-repaired.pdf',
                    sourceRef: signedOriginal,
                    workingCopyRef: signedWorking,
                    isDirty: true,
                    requiresSaveAsOnFirstSave: true,
                    ...(wasEncrypted === undefined ? {} : { wasEncrypted }),
                },
            ],
        });

        const openResults: unknown[] = [];
        const restoring = restoreWorkspaceCheckpoint(checkpoint, {
            activeTabId: ref(null),
            documentSessions,
            restoreGraph: () => {
                tabs.value = [{ id: 'tab-1' }];
            },
            activateTab: () => {},
        });
        await nextTick();
        const document = documentSessions.getSession('tab-1')!;
        document.attachWorkspace(
            'tab-1',
            createWorkspaceExposeFixture({
                handleOpenFileWithResult: async (result) => {
                    openResults.push(result);
                    await document.runOpen(
                        {
                            kind: 'restore',
                            target: {
                                fileName: 'signed-repaired.pdf',
                                originalPath: signedOriginal,
                            },
                        },
                        async () => {
                            document.commitFile({
                                originalPath: signedOriginal,
                                workingCopyPath: signedWorking,
                                isDjvu: false,
                                revisionInfo: null,
                            });
                            return { presentation: Promise.resolve({ status: 'presented' as const }) };
                        },
                    ).finished;
                    return true;
                },
            }),
        );

        await expect(restoring).resolves.toEqual([]);
        expect(openResults).toEqual([
            {
                kind: 'pdf',
                workingPath: signedWorking,
                originalPath: signedOriginal,
                recoveryDirtyBaseline: true,
                requiresSaveAsOnFirstSave: true,
                ...(wasEncrypted === undefined ? {} : { wasEncrypted }),
            },
        ]);
        expect(openResults[0]).not.toHaveProperty('isGenerated');
    });

    it('restores active tab first sequentially on constrained hosts and signals primary settlement before remaining tabs finish', async () => {
        const tabs = ref<ITab[]>([]);
        const documentSessions = useWorkspaceDocumentSessions({
            activeTabId: ref(null),
            tabs,
        });
        const activePath = requireDocumentRef('/documents/active.pdf');
        const bgPath = requireDocumentRef('/documents/background.pdf');
        const bgWorking = requireDocumentRef('/managed/background-working.pdf');
        const checkpoint = cast<IWorkspaceCheckpoint>({
            version: 1,
            capturedAt: requireEpochMs(1),
            activePaneId: requirePaneId('pane-1'),
            activeTabId: requireTabId('tab-active'),
            layout: null,
            panes: [
                {
                    paneId: requirePaneId('pane-1'),
                    tabIds: [requireTabId('tab-bg'), requireTabId('tab-active')],
                    activeTabId: requireTabId('tab-active'),
                },
            ],
            tabs: [
                // Background dirty tab appears BEFORE the active tab in checkpoint order.
                {
                    ...checkpointTab('tab-bg', 'pane-1', { currentPage: 1, zoom: 1, zoomMode: 'fit-width' }),
                    fileName: 'background.pdf',
                    sourceRef: bgPath,
                    workingCopyRef: bgWorking,
                    isDirty: true,
                },
                {
                    ...checkpointTab('tab-active', 'pane-1', { currentPage: 3, zoom: 1.25, zoomMode: 'custom' }),
                    fileName: 'active.pdf',
                    sourceRef: activePath,
                    workingCopyRef: requireDocumentRef('/managed/active.pdf'),
                    isDirty: false,
                },
            ],
        });

        const events: string[] = [];
        const activeGate = Promise.withResolvers<void>();
        const bgGate = Promise.withResolvers<void>();
        let primarySettled = false;

        const restoring = restoreWorkspaceCheckpoint(checkpoint, {
            activeTabId: ref(null),
            documentSessions,
            restoreGraph: () => {
                tabs.value = [{ id: 'tab-bg' }, { id: 'tab-active' }];
            },
            activateTab: () => {},
            sequential: true,
            onPrimaryTabSettled: () => {
                primarySettled = true;
                events.push('primary-settled');
            },
        });
        await nextTick();

        const activeSession = documentSessions.getSession('tab-active')!;
        activeSession.attachWorkspace(
            'tab-active',
            createWorkspaceExposeFixture({
                waitForDocumentOpenSettled: async () => {
                    events.push('active-start');
                    await activeGate.promise;
                    await activeSession.runOpen(
                        { kind: 'open', target: { fileName: 'active.pdf', originalPath: activePath } },
                        async () => {
                            activeSession.commitFile({ originalPath: activePath, isDjvu: false, revisionInfo: null });
                            return { presentation: Promise.resolve({ status: 'presented' as const }) };
                        },
                    ).finished;
                    events.push('active-done');
                },
            }),
        );
        const bgSession = documentSessions.getSession('tab-bg')!;
        bgSession.attachWorkspace(
            'tab-bg',
            createWorkspaceExposeFixture({
                handleOpenFileWithResult: async () => {
                    events.push('bg-start');
                    await bgGate.promise;
                    await bgSession.runOpen({ kind: 'restore', target: { fileName: 'background.pdf', originalPath: bgPath } }, async () => {
                        bgSession.commitFile({ originalPath: bgPath, workingCopyPath: bgWorking, isDjvu: false, revisionInfo: null });
                        return { presentation: Promise.resolve({ status: 'presented' as const }) };
                    }).finished;
                    events.push('bg-done');
                    return true;
                },
            }),
        );

        await vi.waitFor(() => expect(events).toEqual(['active-start']));
        // Background dirty tab MUST NOT have started while active tab is still restoring.
        expect(primarySettled).toBe(false);

        activeGate.resolve();
        await vi.waitFor(() => expect(primarySettled).toBe(true));
        await vi.waitFor(() => expect(events).toEqual(['active-start', 'active-done', 'primary-settled', 'bg-start']));

        bgGate.resolve();
        await expect(restoring).resolves.toEqual([]);
        expect(events).toEqual(['active-start', 'active-done', 'primary-settled', 'bg-start', 'bg-done']);
    });

    it('gates split-pane clean document auto-opens until each tab reaches its sequential turn', async () => {
        const tabs = ref<ITab[]>([]);
        const documentSessions = useWorkspaceDocumentSessions({
            activeTabId: ref(null),
            tabs,
        });
        const pane1Path = requireDocumentRef('/documents/pane-1.pdf');
        const pane2Path = requireDocumentRef('/documents/pane-2.pdf');
        const checkpoint = cast<IWorkspaceCheckpoint>({
            version: 1,
            capturedAt: requireEpochMs(1),
            activePaneId: requirePaneId('pane-1'),
            activeTabId: requireTabId('tab-1'),
            layout: null,
            panes: [
                {
                    paneId: requirePaneId('pane-1'),
                    tabIds: [requireTabId('tab-1')],
                    activeTabId: requireTabId('tab-1'),
                },
                {
                    paneId: requirePaneId('pane-2'),
                    tabIds: [requireTabId('tab-2')],
                    activeTabId: requireTabId('tab-2'),
                },
            ],
            tabs: [
                {
                    ...checkpointTab('tab-1', 'pane-1', { currentPage: 1, zoom: 1, zoomMode: 'fit-width' }),
                    fileName: 'pane-1.pdf',
                    sourceRef: pane1Path,
                    workingCopyRef: requireDocumentRef('/managed/pane-1.pdf'),
                    isDirty: false,
                },
                {
                    ...checkpointTab('tab-2', 'pane-2', { currentPage: 2, zoom: 1, zoomMode: 'fit-width' }),
                    fileName: 'pane-2.pdf',
                    sourceRef: pane2Path,
                    workingCopyRef: requireDocumentRef('/managed/pane-2.pdf'),
                    isDirty: false,
                },
            ],
        });

        const openedOrder: string[] = [];
        const gate1 = Promise.withResolvers<void>();
        const gate2 = Promise.withResolvers<void>();

        const restoring = restoreWorkspaceCheckpoint(checkpoint, {
            activeTabId: ref(null),
            documentSessions,
            restoreGraph: () => {
                tabs.value = [{ id: 'tab-1' }, { id: 'tab-2' }];
            },
            activateTab: () => {},
            sequential: true,
        });
        await nextTick();

        const session1 = documentSessions.getSession('tab-1')!;
        const session2 = documentSessions.getSession('tab-2')!;
        // Pane 2 must remain deferred while pane 1 is restoring so its visible view does not auto-open concurrently.
        expect(session1.snapshot.value.deferredRestore).toBe(false);
        expect(session2.snapshot.value.deferredRestore).toBe(true);

        session1.attachWorkspace(
            'tab-1',
            createWorkspaceExposeFixture({
                waitForDocumentOpenSettled: async () => {
                    openedOrder.push('pane-1-start');
                    expect(session2.snapshot.value.deferredRestore).toBe(true);
                    await gate1.promise;
                    await session1.runOpen({ kind: 'restore', target: { fileName: 'pane-1.pdf', originalPath: pane1Path } }, async () => {
                        session1.commitFile({ originalPath: pane1Path, isDjvu: false, revisionInfo: null });
                        return { presentation: Promise.resolve({ status: 'presented' as const }) };
                    }).finished;
                    openedOrder.push('pane-1-done');
                },
            }),
        );
        session2.attachWorkspace(
            'tab-2',
            createWorkspaceExposeFixture({
                waitForDocumentOpenSettled: async () => {
                    expect(session2.snapshot.value.deferredRestore).toBe(false);
                    openedOrder.push('pane-2-start');
                    await gate2.promise;
                    await session2.runOpen({ kind: 'restore', target: { fileName: 'pane-2.pdf', originalPath: pane2Path } }, async () => {
                        session2.commitFile({ originalPath: pane2Path, isDjvu: false, revisionInfo: null });
                        return { presentation: Promise.resolve({ status: 'presented' as const }) };
                    }).finished;
                    openedOrder.push('pane-2-done');
                },
            }),
        );

        await vi.waitFor(() => expect(openedOrder).toEqual(['pane-1-start']));
        expect(session2.snapshot.value.deferredRestore).toBe(true);

        gate1.resolve();
        await vi.waitFor(() => expect(openedOrder).toEqual(['pane-1-start', 'pane-1-done', 'pane-2-start']));
        expect(session2.snapshot.value.deferredRestore).toBe(false);

        gate2.resolve();
        await expect(restoring).resolves.toEqual([]);
        expect(openedOrder).toEqual(['pane-1-start', 'pane-1-done', 'pane-2-start', 'pane-2-done']);
    });

    it('awaits a formerly hidden deferred tab when releasing its deferral starts an open synchronously', async () => {
        const tabs = ref<ITab[]>([]);
        const documentSessions = useWorkspaceDocumentSessions({
            activeTabId: ref(null),
            tabs,
        });
        const pane1Path = requireDocumentRef('/documents/active.pdf');
        const selectedHiddenPath = requireDocumentRef('/documents/selected-hidden.pdf');
        const pane2Path = requireDocumentRef('/documents/pane-2.pdf');
        const checkpoint = cast<IWorkspaceCheckpoint>({
            version: 1,
            capturedAt: requireEpochMs(1),
            activePaneId: requirePaneId('pane-1'),
            activeTabId: requireTabId('tab-1'),
            layout: null,
            panes: [
                {
                    paneId: requirePaneId('pane-1'),
                    tabIds: [requireTabId('tab-1'), requireTabId('tab-hidden')],
                    activeTabId: requireTabId('tab-1'),
                },
                {
                    paneId: requirePaneId('pane-2'),
                    tabIds: [requireTabId('tab-2')],
                    activeTabId: requireTabId('tab-2'),
                },
            ],
            tabs: [
                {
                    ...checkpointTab('tab-1', 'pane-1', { currentPage: 1, zoom: 1, zoomMode: 'fit-width' }),
                    fileName: 'active.pdf',
                    sourceRef: pane1Path,
                    workingCopyRef: requireDocumentRef('/managed/active.pdf'),
                    isDirty: false,
                },
                {
                    ...checkpointTab('tab-hidden', 'pane-1', { currentPage: 4, zoom: 1, zoomMode: 'fit-width' }),
                    fileName: 'selected-hidden.pdf',
                    sourceRef: selectedHiddenPath,
                    workingCopyRef: requireDocumentRef('/managed/selected-hidden.pdf'),
                    isDirty: false,
                },
                {
                    ...checkpointTab('tab-2', 'pane-2', { currentPage: 2, zoom: 1, zoomMode: 'fit-width' }),
                    fileName: 'pane-2.pdf',
                    sourceRef: pane2Path,
                    workingCopyRef: requireDocumentRef('/managed/pane-2.pdf'),
                    isDirty: false,
                },
            ],
        });

        const events: string[] = [];
        const hiddenGate = Promise.withResolvers<void>();
        let hiddenOpenPromise: Promise<unknown> | null = null;

        const restoring = restoreWorkspaceCheckpoint(checkpoint, {
            activeTabId: ref(null),
            documentSessions,
            restoreGraph: () => {
                tabs.value = [{ id: 'tab-1' }, { id: 'tab-hidden' }, { id: 'tab-2' }];
            },
            activateTab: () => {},
            sequential: true,
        });
        await nextTick();

        const session1 = documentSessions.getSession('tab-1')!;
        const hiddenSession = documentSessions.getSession('tab-hidden')!;
        const session2 = documentSessions.getSession('tab-2')!;

        // Simulate the reader selecting `tab-hidden` so releasing its deferral starts an open synchronously.
        const origRelease = hiddenSession.releaseDeferredRestore.bind(hiddenSession);
        hiddenSession.releaseDeferredRestore = () => {
            origRelease();
            if (!hiddenOpenPromise) {
                events.push('hidden-start');
                hiddenOpenPromise = hiddenSession.runOpen(
                    { kind: 'restore', target: { fileName: 'selected-hidden.pdf', originalPath: selectedHiddenPath } },
                    async () => {
                        await hiddenGate.promise;
                        hiddenSession.commitFile({ originalPath: selectedHiddenPath, isDjvu: false, revisionInfo: null });
                        return { presentation: Promise.resolve({ status: 'presented' as const }) };
                    },
                ).finished;
            }
        };

        session1.attachWorkspace(
            'tab-1',
            createWorkspaceExposeFixture({
                waitForDocumentOpenSettled: async () => {
                    events.push('pane-1-done');
                },
            }),
        );
        hiddenSession.attachWorkspace(
            'tab-hidden',
            createWorkspaceExposeFixture({
                waitForDocumentOpenSettled: async () => {
                    await hiddenOpenPromise;
                    events.push('hidden-done');
                },
            }),
        );
        session2.attachWorkspace(
            'tab-2',
            createWorkspaceExposeFixture({
                waitForDocumentOpenSettled: async () => {
                    events.push('pane-2-start');
                },
            }),
        );

        await vi.waitFor(() => expect(events).toEqual(['pane-1-done', 'hidden-start']));
        // Pane 2 must NOT start while the user-selected formerly hidden tab is still opening.
        expect(session2.snapshot.value.deferredRestore).toBe(true);

        hiddenGate.resolve();
        await expect(restoring).resolves.toEqual([]);
        expect(events).toEqual(['pane-1-done', 'hidden-start', 'hidden-done', 'pane-2-start']);
    });

    it('uses live pane selection so switching away from a secondary clean tab does not stall later dirty tabs', async () => {
        const tabs = ref<ITab[]>([]);
        const documentSessions = useWorkspaceDocumentSessions({
            activeTabId: ref(null),
            tabs,
        });
        const pane1Path = requireDocumentRef('/documents/pane-1.pdf');
        const pane2CleanPath = requireDocumentRef('/documents/pane-2-clean.pdf');
        const dirtyPath = requireDocumentRef('/documents/dirty.pdf');
        const dirtyWorking = requireDocumentRef('/managed/dirty-working.pdf');
        const checkpoint = cast<IWorkspaceCheckpoint>({
            version: 1,
            capturedAt: requireEpochMs(1),
            activePaneId: requirePaneId('pane-1'),
            activeTabId: requireTabId('tab-1'),
            layout: null,
            panes: [
                {
                    paneId: requirePaneId('pane-1'),
                    tabIds: [requireTabId('tab-1')],
                    activeTabId: requireTabId('tab-1'),
                },
                {
                    paneId: requirePaneId('pane-2'),
                    tabIds: [requireTabId('tab-2-clean'), requireTabId('tab-3-dirty')],
                    activeTabId: requireTabId('tab-2-clean'),
                },
            ],
            tabs: [
                {
                    ...checkpointTab('tab-1', 'pane-1', { currentPage: 1, zoom: 1, zoomMode: 'fit-width' }),
                    fileName: 'pane-1.pdf',
                    sourceRef: pane1Path,
                    workingCopyRef: requireDocumentRef('/managed/pane-1.pdf'),
                    isDirty: false,
                },
                {
                    ...checkpointTab('tab-2-clean', 'pane-2', { currentPage: 3, zoom: 1, zoomMode: 'fit-width' }),
                    fileName: 'pane-2-clean.pdf',
                    sourceRef: pane2CleanPath,
                    workingCopyRef: requireDocumentRef('/managed/pane-2-clean.pdf'),
                    isDirty: false,
                },
                {
                    ...checkpointTab('tab-3-dirty', 'pane-2', { currentPage: 2, zoom: 1, zoomMode: 'fit-width' }),
                    fileName: 'dirty.pdf',
                    sourceRef: dirtyPath,
                    workingCopyRef: dirtyWorking,
                    isDirty: true,
                },
            ],
        });

        const liveShown = new Set<string>(['tab-1', 'tab-2-clean']);
        const pane1Gate = Promise.withResolvers<void>();
        const events: string[] = [];

        const restoring = restoreWorkspaceCheckpoint(checkpoint, {
            activeTabId: ref(null),
            documentSessions,
            restoreGraph: () => {
                tabs.value = [{ id: 'tab-1' }, { id: 'tab-2-clean' }, { id: 'tab-3-dirty' }];
            },
            activateTab: () => {},
            isTabShown: (tabId) => liveShown.has(tabId),
            sequential: true,
        });
        await nextTick();

        const session1 = documentSessions.getSession('tab-1')!;
        const session3 = documentSessions.getSession('tab-3-dirty')!;
        session1.attachWorkspace(
            'tab-1',
            createWorkspaceExposeFixture({
                waitForDocumentOpenSettled: async () => {
                    await pane1Gate.promise;
                    events.push('pane-1-done');
                },
            }),
        );
        session3.attachWorkspace(
            'tab-3-dirty',
            createWorkspaceExposeFixture({
                handleOpenFileWithResult: async () => {
                    events.push('dirty-restored');
                    await session3.runOpen({ kind: 'restore', target: { fileName: 'dirty.pdf', originalPath: dirtyPath } }, async () => {
                        session3.commitFile({ originalPath: dirtyPath, workingCopyPath: dirtyWorking, isDjvu: false, revisionInfo: null });
                        return { presentation: Promise.resolve({ status: 'presented' as const }) };
                    }).finished;
                    return true;
                },
            }),
        );

        // User switches pane 2 away from `tab-2-clean` (never mounted) before `tab-1` finishes.
        liveShown.delete('tab-2-clean');
        pane1Gate.resolve();

        await expect(restoring).resolves.toEqual([]);
        expect(events).toEqual(['pane-1-done', 'dirty-restored']);
    });
});
