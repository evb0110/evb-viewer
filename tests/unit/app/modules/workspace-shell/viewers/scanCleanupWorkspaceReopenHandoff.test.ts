import {FULL_SCAN_CLEANUP_SUPPORT} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import {computed, effectScope, nextTick, ref, shallowRef} from 'vue';
import type {IWorkspaceExpose} from '@app/types/workspaceExpose';
import type {IWorkspaceDocumentController} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {createScanCleanupOutputSaveAs} from '@app/modules/workspace-shell/composables/scanCleanupOutputTab';
import {createWorkspaceDocumentView} from '@app/modules/workspace-shell/document-sessions/createWorkspaceDocumentView';
import {cast} from '@tests/helpers/cast';
import type {TTranslateFn} from '@i18n-app';
import type {IScanCleanupCapability, TScanCleanupJobState} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {requireDocumentRef, type TDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {requireJobId, type TJobId} from '@contracts/shared';
import {requireEpochMs} from '@contracts/timestamps';
import {
    createDocumentPageSourceLifecycle,
    type IDocumentPageSourceTransition,
} from '@app/modules/document-viewer/page-source-renderer/documentPageSourceFeaturePackState';

const capability = vi.hoisted(() => ({value: null as IScanCleanupCapability | null}));

vi.mock('@app/utils/getScanCleanupCapability', () => ({getScanCleanupCapability: () => capability.value}));

// A tab's document with its own views, mounted where a workspace is given.
function createDocument(identity: Record<string, string>, views: Record<string, IWorkspaceExpose | null>) {
    const records = shallowRef(
        new Map(
            Object.entries(views).map(([tabId, workspace]) => {
                const view = createWorkspaceDocumentView(tabId, {isDocumentFailed: () => false});
                if (workspace) {
                    view.mount(workspace);
                }
                return [tabId, view] as const;
            }),
        ),
    );
    const snapshot = ref({identity: {...identity}});
    const controller = cast<IWorkspaceDocumentController>({
        views: records,
        getView: (tabId: string) => records.value.get(tabId) ?? null,
        attachWorkspace: (tabId: string, workspace: IWorkspaceExpose) => records.value.get(tabId)?.mount(workspace),
        removeView: (tabId: string) => records.value.get(tabId)?.retire(),
        snapshot,
    });
    return {
        controller,
        updateIdentity(patch: Record<string, string>) {
            snapshot.value = {
                identity: {
                    ...snapshot.value.identity,
                    ...patch,
                },
            };
        },
    };
}

function progress(processedCount = 0, totalPages = 1) {
    return {
        stage: 'rendering' as const,
        completedUnits: processedCount,
        totalUnits: totalPages,
        percent: (processedCount / totalPages) * 100,
        completedPageNumbers: Array.from({length: processedCount}, (_, index) => index + 1),
    };
}

describe('scan-cleanup workspace reopen handoff', () => {
    beforeEach(() => {
        vi.resetModules();
    });

    it('keeps scan invalidation owned until the generated document supersedes the source', async () => {
        const sourceRef = requireDocumentRef('/source/book.pdf');
        const outputRef = requireDocumentRef('/managed/book-cleaned.pdf');
        const src = ref<TDocumentRef | null>(sourceRef);
        const revision = ref(requireDocumentRevisionToken('scan-source-revision'));
        const scope = effectScope();
        const lifecycle = scope.run(() =>
            createDocumentPageSourceLifecycle({
                chassisAuthority: null,
                readIsActive: () => true,
                readRevisionToken: () => revision.value,
                readSrc: () => src.value,
            }),
        )!;
        const reopenGate = Promise.withResolvers<undefined>();
        const reopenCommitted = Promise.withResolvers<undefined>();
        const transitions: IDocumentPageSourceTransition[] = [];
        lifecycle.channel.subscribe(async (transition) => {
            transitions.push(transition);
            if (transition.fence.src !== outputRef) {
                return;
            }
            await reopenGate.promise;
            if (transition.isCurrent()) {
                reopenCommitted.resolve(undefined);
            }
        });
        lifecycle.start();
        await vi.waitFor(() => expect(transitions).toHaveLength(1));
        const sourceTransition = transitions[0]!;

        let jobStateListener: (state: TScanCleanupJobState) => void = () => undefined;
        capability.value = {
            getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
            preview: vi.fn(),
            cancelPreview: vi.fn(),
            detectAll: vi.fn(),
            cancelDetection: vi.fn(),
            getDetectionJobState: vi.fn(),
            subscribeDetectionJob: vi.fn(),
            start: vi.fn(async () => ({
                started: true as const,
                jobId: requireJobId('scan-handoff-job'),
                outputPdfPath: outputRef,
            })),
            cancel: vi.fn(async () => true),
            getJobState: vi.fn(async () => null),
            subscribeJob: vi.fn(async (jobId: TJobId) => ({
                jobId,
                status: 'running' as const,
                progress: progress(),
                updatedAtMs: requireEpochMs(1),
            })),
            reconnectJob: vi.fn(async () => null),
            pruneGeneratedOutputs: vi.fn(async () => 0),
            onPreviewRaw: vi.fn(() => () => undefined),
            onJobState: vi.fn((listener) => {
                jobStateListener = listener;
                return () => undefined;
            }),
            onDetectionJobState: vi.fn(() => () => undefined),
            onSettingsChanged: vi.fn(() => () => undefined),
        };

        const coordinator = await import('@app/modules/scan-cleanup/runtime/scanCleanupRunCoordinator');
        const cleanup = coordinator.installScanCleanupRunCoordinator({
            openGeneratedPdf: async (path) => {
                src.value = requireDocumentRef(path);
                revision.value = requireDocumentRevisionToken('scan-output-revision');
                await nextTick();
                await reopenCommitted.promise;
                return true;
            },
            createCompletedOutputSaveAs: vi.fn(() => async () => undefined),
            t: ((key: string) => key) as never,
            locale: () => 'en',
            toast: {add: vi.fn()},
        });

        try {
            await coordinator.startScanCleanup({
                ownerId: 'scan-handoff-owner',
                documentRevision: revision.value,
                sourcePdfPath: sourceRef,
                options: expect.anything() as never,
            });
            jobStateListener({
                jobId: requireJobId('scan-handoff-job'),
                status: 'completed',
                outputPdfPath: outputRef,
                summary: {
                    inputPages: 1,
                    outputPages: 1,
                    spreadsSplit: 0,
                    offcutsDiscarded: 0,
                    deskewSkipped: 0,
                    cropSkipped: 0,
                    excludedPages: 0,
                    blankPagesSkipped: 0,
                    warnings: [],
                },
                partial: false,
                progress: progress(1),
                updatedAtMs: requireEpochMs(2),
            });

            await vi.waitFor(() => expect(transitions).toHaveLength(2));
            const outputTransition = transitions[1]!;
            expect(outputTransition.fence).toMatchObject({
                documentRevision: 'scan-output-revision',
                src: outputRef,
            });
            expect(sourceTransition.isCurrent()).toBe(false);
            expect(outputTransition.isCurrent()).toBe(true);
            expect(coordinator.isScanCleanupRunning.value).toBe(true);

            reopenGate.resolve(undefined);
            await vi.waitFor(() => expect(coordinator.isScanCleanupRunning.value).toBe(false));
            expect(coordinator.scanCleanupRun.activeJobId).toBeNull();
        } finally {
            cleanup();
            lifecycle.dispose();
            scope.stop();
        }
    });

    it.each([
        'background',
        'title-renamed',
        'save-as-renamed',
        'reloaded',
        'moved-window',
        'reopen-same-path',
        'closed-before-click',
        'closed-during-dialog',
        'cancelled-dialog',
        'cold-output',
        'removed-before-mount',
    ])('keeps completion Save As attached to its document: %s', async (scenario) => {
        const scratch = await mkdtemp(join(tmpdir(), 'cleanup-completion-session-'));
        const savedPath = join(scratch, 'saved.pdf');
        const outputPath = '/managed/cleaned.pdf';
        const toastAdd = vi.fn();
        const workspaces: Record<string, IWorkspaceExpose> = {
            other: cast<IWorkspaceExpose>({
                handleSaveAs: async () => {
                    await writeFile(savedPath, 'OTHER-DOCUMENT-BYTES');
                    return true;
                },
            }),
            // Another view of the output document, in a second tab.
            linked: cast<IWorkspaceExpose>({
                handleSaveAs: async () => {
                    await writeFile(savedPath, 'LINKED-VIEW-BYTES');
                    return true;
                },
            }),
            output: cast<IWorkspaceExpose>({
                handleSaveAs: async () => {
                    if (scenario === 'closed-during-dialog') {
                        delete sessions.value.output;
                        return false;
                    }
                    if (scenario === 'cancelled-dialog') {
                        return false;
                    }
                    await writeFile(savedPath, scenario === 'reopen-same-path' ? 'REOPENED-DOCUMENT-BYTES' : 'CLEANUP-OUTPUT-BYTES');
                    return true;
                },
            }),
        };
        const cold = scenario === 'cold-output' || scenario === 'removed-before-mount';
        const outputFixture = createDocument(
            {
                documentInstanceId: 'completed-document',
                originalPath: outputPath,
                workingCopyPath: '/working/output.pdf',
                documentRef: '/working/output.pdf',
            },
            {
                output: cold ? null : workspaces.output!,
                ...(scenario === 'removed-before-mount' ? {'output-linked': workspaces.linked!} : {}),
            },
        );
        const output = outputFixture.controller;
        const other = createDocument(
            {
                documentInstanceId: 'other-document',
                originalPath: '/other.pdf',
                workingCopyPath: '/working/other.pdf',
                documentRef: '/working/other.pdf',
            },
            {other: workspaces.other!},
        ).controller;
        const sessions = shallowRef<Record<string, IWorkspaceDocumentController>>({
            output,
            other,
            ...(scenario === 'removed-before-mount' ? {'output-linked': output} : {}),
        });
        // Showing a cold tab mounts its workspace after a later render.
        const activateTab = (tabId: string) =>
            setTimeout(() => {
                if (scenario === 'cold-output') {
                    output.attachWorkspace(tabId, workspaces.output!);
                }
                if (scenario === 'removed-before-mount') {
                    delete sessions.value.output;
                    output.removeView(tabId);
                }
            }, 0);
        // The notice is created while this document is open. Its action is
        // then used after the reader changes the workspace.
        const save = createScanCleanupOutputSaveAs(
            outputPath,
            computed(() => sessions.value),
            activateTab,
            {add: toastAdd},
            cast<TTranslateFn>((key: string) => key),
        );
        if (scenario === 'save-as-renamed') {
            outputFixture.updateIdentity({
                originalPath: requireDocumentRef('/saved/new-name.pdf'),
                workingCopyPath: requireDocumentRef('/working/new-name.pdf'),
                documentRef: requireDocumentRef('/working/new-name.pdf'),
            });
        }
        if (scenario === 'reloaded') {
            outputFixture.updateIdentity({
                workingCopyPath: requireDocumentRef('/working/reloaded.pdf'),
                documentRef: requireDocumentRef('/working/reloaded.pdf'),
            });
        }
        if (scenario === 'title-renamed') {
            outputFixture.updateIdentity({fileName: 'Renamed title'});
        }
        if (scenario === 'reopen-same-path') {
            sessions.value.output = cast<IWorkspaceDocumentController>({
                views: output.views,
                getView: output.getView,
                snapshot: ref({
                    identity: {
                        documentInstanceId: 'replacement-document',
                        originalPath: outputPath,
                        workingCopyPath: '/working/replacement.pdf',
                        documentRef: '/working/replacement.pdf',
                    },
                }),
            });
        }
        if (scenario === 'moved-window' || scenario === 'closed-before-click') {
            delete sessions.value.output;
        }
        const shouldSave = ![
            'save-as-renamed',
            'moved-window',
            'reopen-same-path',
            'closed-before-click',
            'closed-during-dialog',
            'cancelled-dialog',
            'removed-before-mount',
        ].includes(scenario);
        const shouldWarn = ['save-as-renamed', 'moved-window', 'reopen-same-path', 'closed-before-click', 'closed-during-dialog'].includes(
            scenario,
        );
        try {
            const success = await save();
            const bytes = await readFile(savedPath, 'utf8').catch(() => null);
            expect({
                success,
                bytes,
                warnings: toastAdd.mock.calls.map(([toast]) => toast.title),
            }).toEqual({
                success: shouldSave,
                bytes: shouldSave ? 'CLEANUP-OUTPUT-BYTES' : null,
                warnings: shouldWarn ? ['scanCleanup.outputClosedBeforeSaveAs'] : [],
            });
        } finally {
            await rm(scratch, {
                recursive: true,
                force: true,
            });
        }
    });

    it('marks scan-cleanup generated PDFs as generated, forwards the handoff signal, and avoids false failure when already open', async () => {
        const outputRef = requireDocumentRef('/managed/cleaned-scan.pdf');
        const workingRef = requireDocumentRef('/working/cleaned-scan.pdf');
        const openDocumentDirectBatch = vi.fn(async () => ({
            kind: 'pdf' as const,
            workingPath: workingRef,
            originalPath: outputRef,
        }));
        const cleanupFile = vi.fn(async () => undefined);
        vi.doMock('@app/utils/platformDocuments', () => ({
            getDocumentOpenCapability: () => ({openDocumentDirectBatch}),
            getDocumentWorkingCopyCapability: () => ({cleanupFile}),
        }));
        try {
            const {isWorkingCopyOwnedByAnyTab, openScanCleanupGeneratedPdf} =
                await import('@app/modules/workspace-shell/composables/useScanCleanupRunCoordinator');
            const controller = new AbortController();
            const handleOpenInNewTab = vi.fn(async () => false);

            const opened = await openScanCleanupGeneratedPdf(outputRef, controller.signal, handleOpenInNewTab, (ref) => ref === outputRef);

            expect(opened).toBe(true);
            expect(handleOpenInNewTab).toHaveBeenCalledWith(
                {
                    kind: 'pdf',
                    workingPath: workingRef,
                    originalPath: outputRef,
                    isGenerated: true,
                },
                undefined,
                {
                    // Staged behind the cleanup page until its first page is painted.
                    activate: expect.any(Promise),
                    signal: controller.signal,
                },
            );
            expect(cleanupFile).not.toHaveBeenCalled();

            // When handleOpenInNewTab returns false after abort, preserve the working copy if a session
            // already committed it before reaching `presented` (even while `identity.workingCopyPath` is still null).
            const openingSession = cast<IWorkspaceDocumentController>({
                file: shallowRef({
                    originalPath: outputRef,
                    workingCopyPath: workingRef,
                    revisionInfo: null,
                    revisionToken: null,
                    isDjvu: false,
                    sourceSha256: null,
                }),
                snapshot: ref({
                    phase: 'opening',
                    failure: null,
                    identity: {
                        documentInstanceId: 'opening-output',
                        originalPath: outputRef,
                        workingCopyPath: null,
                        documentRef: outputRef,
                    },
                }),
            });
            expect(isWorkingCopyOwnedByAnyTab(workingRef, {'opening-tab': openingSession})).toBe(true);
            expect(isWorkingCopyOwnedByAnyTab(workingRef, {})).toBe(false);

            controller.abort();
            const ownedController = new AbortController();
            const openedOwned = await openScanCleanupGeneratedPdf(
                outputRef,
                ownedController.signal,
                async () => {
                    ownedController.abort();
                    return false;
                },
                () => false,
                (ref) => isWorkingCopyOwnedByAnyTab(ref, {'opening-tab': openingSession}),
            );
            expect(openedOwned).toBe(false);
            expect(cleanupFile).not.toHaveBeenCalled();

            // When no session owns the working copy, discard it so it does not leak.
            const unownedController = new AbortController();
            const openedUnowned = await openScanCleanupGeneratedPdf(
                outputRef,
                unownedController.signal,
                async () => false,
                () => false,
                (ref) => isWorkingCopyOwnedByAnyTab(ref, {}),
            );
            expect(openedUnowned).toBe(false);
            expect(cleanupFile).toHaveBeenCalledWith(workingRef);
        } finally {
            vi.doUnmock('@app/utils/platformDocuments');
        }
    });
    it.each(['tab', 'pane'] as const)(
        'keeps a %s the reader selected while the output was still opening in front when the output is shown',
        async (selected) => {
            const outputRef = requireDocumentRef('/managed/cleaned-scan.pdf');
            const workingRef = requireDocumentRef('/working/cleaned-scan.pdf');
            const workingCopyOpen = Promise.withResolvers<{kind: 'pdf'; workingPath: TDocumentRef; originalPath: TDocumentRef}>();
            vi.doMock('@app/utils/platformDocuments', () => ({
                getDocumentOpenCapability: () => ({openDocumentDirectBatch: () => workingCopyOpen.promise}),
                getDocumentWorkingCopyCapability: () => ({cleanupFile: async () => undefined}),
            }));
            const state = new Map<string, ReturnType<typeof ref>>();
            vi.stubGlobal('useState', <T>(key: string, init: () => T) => {
                if (!state.has(key)) {
                    state.set(key, ref(init()));
                }
                return state.get(key);
            });
            try {
                const {openScanCleanupGeneratedPdf} = await import('@app/modules/workspace-shell/composables/useScanCleanupRunCoordinator');
                const {useEditorPanesManager} = await import('@app/modules/workspace-shell/composables/useEditorPanesManager');
                const manager = useEditorPanesManager({isTabEmpty: () => false});
                manager.ensureAtLeastOneTab();
                const pane = manager.panes.value[0]!;
                const other = manager.activeTabId.value!;
                manager.createTab({paneId: pane.paneId, activate: true});
                let outputTabId: string | null = null;

                const opening = openScanCleanupGeneratedPdf(
                    outputRef,
                    new AbortController().signal,
                    async (_result, paneId, placement = {activate: true}) => {
                        outputTabId = manager.createTab({paneId: paneId ?? manager.activePaneId.value, activate: placement.activate}).id;
                        return true;
                    },
                    () => false,
                    () => false,
                    manager.captureForeground(),
                );
                // The reader moves on before the working copy arrives, so before the output's tab exists.
                if (selected === 'tab') {
                    manager.activateTab(pane.paneId, other);
                } else {
                    manager.createTab({paneId: manager.splitPane(pane.paneId, 'right'), activate: true});
                }
                const front = {activePaneId: manager.activePaneId.value, activeTabId: manager.activeTabId.value};
                workingCopyOpen.resolve({kind: 'pdf', workingPath: workingRef, originalPath: outputRef});

                expect(await opening).toBe(true);
                await Promise.resolve();
                expect({activePaneId: manager.activePaneId.value, activeTabId: manager.activeTabId.value}).toEqual(front);
                // The output joined its tab bar as an ordinary tab.
                expect(outputTabId).not.toBeNull();
                expect([...manager.stagedTabIds.value]).toEqual([]);
                expect(manager.getPaneByTabId(outputTabId!)).not.toBeNull();
            } finally {
                vi.unstubAllGlobals();
                vi.doUnmock('@app/utils/platformDocuments');
            }
        },
    );

    it('reports a generated open that failed but kept its working copy in its tab as not opened', async () => {
        const outputRef = requireDocumentRef('/managed/cleaned-scan.pdf');
        const workingRef = requireDocumentRef('/working/cleaned-scan.pdf');
        const openDocumentDirectBatch = vi.fn(async () => ({
            kind: 'pdf' as const,
            workingPath: workingRef,
            originalPath: outputRef,
        }));
        const cleanupFile = vi.fn(async () => undefined);
        vi.doMock('@app/utils/platformDocuments', () => ({
            getDocumentOpenCapability: () => ({openDocumentDirectBatch}),
            getDocumentWorkingCopyCapability: () => ({cleanupFile}),
        }));
        try {
            const {openScanCleanupGeneratedPdf} = await import('@app/modules/workspace-shell/composables/useScanCleanupRunCoordinator');
            // The failed open keeps the output in its tab for Retry and Save
            // As, whose session then rests as presented without a failure.
            let retained = false;
            const opened = await openScanCleanupGeneratedPdf(
                outputRef,
                new AbortController().signal,
                async () => {
                    retained = true;
                    return false;
                },
                () => retained,
                () => retained,
            );

            expect(opened).toBe(false);
            expect(cleanupFile).not.toHaveBeenCalled();
        } finally {
            vi.doUnmock('@app/utils/platformDocuments');
        }
    });
});
