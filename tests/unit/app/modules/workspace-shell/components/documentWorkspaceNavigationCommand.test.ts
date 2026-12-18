// @vitest-environment happy-dom

import { runBrowserLock } from '@app/platform/browser/runBrowserLock';
import { afterAll, afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, inject, nextTick, ref, shallowRef } from 'vue';
import type { App, Ref } from 'vue';
import { requireDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import {
    documentOpenSurfaceSessionKey,
    type IDocumentOpenSurfaceSession,
} from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import type { IPdfSemanticAnchor } from '@contracts/recentReadingView';
import type { IReaderToolbarBinding } from '@app/types/workspaceExpose';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { provideDocumentContextRegistry } from '@app/modules/workspace-shell/documentContext';
import { documentViewDetachKey, useDocumentViewContext, type TDocumentViewDetach } from '@app/modules/workspace-shell/documentViewContext';
import { workspaceViewerChunkLoaders } from '@app/modules/workspace-shell/viewers/workspaceViewerChunkLoaders';
import type { IScrollToPageOptions } from '@app/modules/pdf-viewer/public/viewerTypes';
import { cast } from '@tests/helpers/cast';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requireEpochMs } from '@contracts/timestamps';
import type * as PlatformDocuments from '@app/utils/platformDocuments';
import { seedOpeningSource } from '@app/modules/workspace-shell/document-sessions/recentReadingView';
import DocumentWorkspace from '@app/modules/workspace-shell/components/DocumentWorkspace.vue';
import DocumentSessionHost from '@app/modules/workspace-shell/components/DocumentSessionHost.vue';

vi.mock('@app/utils/appLocaleRuntime', async (importOriginal) => importOriginal());

const recentReadingViews = vi.hoisted(() => ({
    readingView: vi.fn(),
    rememberReadingView: async () => undefined,
}));
vi.mock('@app/utils/platformDocuments', async (importOriginal) => ({
    ...(await importOriginal<typeof PlatformDocuments>()),
    getDocumentRecentFilesCapability: () => ({ recentFiles: recentReadingViews }),
}));

// The window's reader toolbar consumes the shared navigation ticket through
// the binding the mounted workspace lends it.
let readerToolbar: IReaderToolbarBinding | null = null;
const stubPageCount = ref(0);
const surfaceRenders = vi.hoisted(() => ({
    openSurface: null as IDocumentOpenSurfaceSession | null,
    openSurfaces: new Map<string, IDocumentOpenSurfaceSession>(),
    presentations: new Map<
        string,
        {
            presentDocument: () => void;
            clearPresentedDocument: () => void;
            captureReadingAnchor: () => IPdfSemanticAnchor | null;
        }
    >(),
    // The viewer's count of the reader's scrolls and drags.
    interactionEpoch: { value: 0 },
    sidebars: [] as Array<Record<string, unknown>>,
    viewers: [] as Array<Record<string, unknown>>,
}));

vi.mock('@app/modules/pdf-viewer/components/PdfSidebar.vue', () => ({
    default: defineComponent({
        name: 'PdfSidebarStub',
        inheritAttrs: false,
        setup(_props, { attrs }) {
            return () => {
                surfaceRenders.sidebars.push({ ...attrs });
                return h('aside', { class: 'pdf-sidebar-stub' });
            };
        },
    }),
}));

vi.mock('@app/modules/workspace-shell/viewers/workspaceViewerChunkLoaders', () => ({
    workspaceViewerChunkLoaders: {
        chassis: () =>
            Promise.resolve({
                default: defineComponent({
                    name: 'DocumentViewerChassisStub',
                    inheritAttrs: false,
                    setup(_props, { attrs, expose }) {
                        // The workspace owns its open surface; the viewer is where it is shared.
                        const tabId = useDocumentViewContext().tabId;
                        const surface = inject(documentOpenSurfaceSessionKey, null)!;
                        surfaceRenders.openSurface = surface;
                        surfaceRenders.openSurfaces.set(tabId, surface);
                        let presented = false;
                        const presentation = {
                            presentDocument: () => {
                                presented = true;
                            },
                            clearPresentedDocument: () => {
                                presented = false;
                            },
                            captureReadingAnchor: () =>
                                presented
                                    ? {
                                          page: tabId === 'tab-1' ? 3 : 5,
                                          pageXFraction: tabId === 'tab-1' ? 0.42 : 0.72,
                                          pageYFraction: tabId === 'tab-1' ? 0.61 : 0.28,
                                          viewportXFraction: 0.5,
                                          viewportYFraction: 0.5,
                                          affinity: 'center' as const,
                                      }
                                    : null,
                        };
                        surfaceRenders.presentations.set(tabId, presentation);
                        expose({
                            scrollToPage: vi.fn(),
                            ...presentation,
                            getPageCount: () => stubPageCount.value,
                            getViewerContainer: () => null,
                            getReaderInteractionEpoch: () => surfaceRenders.interactionEpoch.value,
                            observeReaderCommand: () => {
                                surfaceRenders.interactionEpoch.value += 1;
                            },
                        });
                        return () => {
                            surfaceRenders.viewers.push({ ...attrs });
                            return h('div', { class: 'document-viewer-chassis-stub' });
                        };
                    },
                }),
            }),
    },
}));

vi.mock('@app/modules/scan-cleanup/public/workspace', () => ({
    ScanCleanupWorkspace: defineComponent({
        name: 'ScanCleanupWorkspaceStub',
        emits: ['done', 'ready'],
        inheritAttrs: false,
        setup:
            (_props, { emit }) =>
            () =>
                h('div', { class: 'scan-cleanup-workspace-stub' }, [
                    h('button', {
                        type: 'button',
                        class: 'scan-cleanup-done-stub',
                        onClick: () => emit('done'),
                    }),
                ]),
    }),
}));

vi.mock('@app/modules/scan-cleanup/public/sourceIdentity', () => ({
    useScanCleanupSourceSha256: () => ({
        sha256: shallowRef(null),
        identity: { state: shallowRef('unavailable'), retry: () => {} },
    }),
    scanCleanupSourceIdentityKey: Symbol('scan-cleanup-source-identity'),
}));

vi.mock('@app/modules/workspace-shell/components/ScanCleanupWorkspaceLoading.vue', () => ({
    default: defineComponent({
        name: 'ScanCleanupWorkspaceLoadingStub',
        emits: ['done', 'ready'],
        inheritAttrs: false,
        setup: () => () => h('div', { class: 'scan-cleanup-workspace-loading-stub' }),
    }),
}));

// Teleport availability polls `import.meta.client`, which only Nuxt defines.
// The unit mount provides the host elements itself, so it reports them ready.
vi.mock('@app/modules/workspace-shell/composables/useWorkspaceHostTeleportAvailability', () => ({
    useWorkspaceHostTeleportAvailability: () => ({
        canTeleportStatus: shallowRef(true),
        canTeleportToolbar: shallowRef(true),
    }),
}));

const nuxtState = new Map<string, unknown>();
vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
vi.stubGlobal('useState', (key: string, initialValue?: () => unknown) => {
    if (!nuxtState.has(key)) {
        nuxtState.set(key, shallowRef(initialValue?.()));
    }
    return nuxtState.get(key);
});
vi.stubGlobal('useCookie', (_key: string, options?: { default?: () => unknown }) => shallowRef(options?.default?.() ?? null));

let mountedApp: App | null = null;
let mountedHost: HTMLElement | null = null;
const teleportTargets: HTMLElement[] = [];

afterAll(() => {
    vi.unstubAllGlobals();
});

afterEach(() => {
    mountedApp?.unmount();
    mountedApp = null;
    mountedHost?.remove();
    mountedHost = null;
    teleportTargets.splice(0).forEach((target) => target.remove());
    readerToolbar = null;
    stubPageCount.value = 0;
    surfaceRenders.sidebars.length = 0;
    surfaceRenders.viewers.length = 0;
    surfaceRenders.openSurface = null;
    surfaceRenders.openSurfaces.clear();
    surfaceRenders.presentations.clear();
    surfaceRenders.interactionEpoch.value = 0;
    nuxtState.clear();
    vi.restoreAllMocks();
    recentReadingViews.readingView.mockReset();
});

function readReaderToolbar() {
    if (!readerToolbar) {
        throw new Error('The workspace never lent its reader toolbar.');
    }
    return readerToolbar;
}

function readToolbarNavigationTicket() {
    return readReaderToolbar().readState().navigationTicket ?? null;
}

async function mountDocumentWorkspace(
    options: {
        initialSurfaceMode?: 'reader' | 'scan-cleanup';
        pendingDocumentPath?: TDocumentRef;
        openSurfaceDocument?: TDocumentRef;
        /** Another tab views the document without a mounted workspace, as a hidden tab does. */
        hiddenSecondView?: boolean;
        linkedSecondView?: boolean;
        detachDocumentView?: TDocumentViewDetach;
        /** The tab names this file, and its previous workspace failed before loading it. */
        failedAssignedPath?: TDocumentRef;
        /** Whether the tab is shown; it stays mounted when switched away. */
        shown?: Ref<boolean>;
    } = {},
) {
    const documentSession = createWorkspaceDocumentController({ tabId: 'tab-1' });
    if (options.failedAssignedPath) {
        documentSession.assign({
            fileName: 'assigned.pdf',
            originalPath: options.failedAssignedPath,
            isDjvu: false,
            isDirty: false,
        });
        documentSession.markFailed({
            message: 'The workspace crashed.',
            failure: null,
        });
    }
    const documentView = documentSession.getView('tab-1')!;
    if (options.hiddenSecondView || options.linkedSecondView) {
        documentSession.addView('tab-2');
    }
    if (options.initialSurfaceMode) {
        documentView.applyViewState({
            ...documentView.viewState.value,
            surfaceMode: options.initialSurfaceMode,
        });
    }
    // An open whose views have not presented its document keeps the tab opening.
    const pendingPresentation = Promise.withResolvers<{ status: 'presented' }>();
    const pendingOpen =
        options.pendingDocumentPath &&
        documentSession.runOpen(
            {
                kind: 'open',
                target: {
                    fileName: 'reopened.pdf',
                    originalPath: options.pendingDocumentPath,
                },
            },
            async () => ({ presentation: pendingPresentation.promise }),
        );
    // Nuxt registers the control primitives globally in the app; unit mounts resolve
    // them to an inert passthrough so the workspace tree itself stays real.
    const designSystemStub = defineComponent({
        name: 'DesignSystemStub',
        inheritAttrs: false,
        setup(_props, { slots }) {
            return () => h('div', slots.default?.({}) ?? []);
        },
    });
    let registry: ReturnType<typeof provideDocumentContextRegistry> | null = null;
    const app = createApp(
        defineComponent({
            setup() {
                registry = provideDocumentContextRegistry();
                return () => [
                    h(DocumentSessionHost, { documentController: documentSession }),
                    ...(options.linkedSecondView ? ['tab-1', 'tab-2'] : ['tab-1']).map((tabId) =>
                        h(cast<never>(DocumentWorkspace), {
                            tabId,
                            isActive: tabId === 'tab-1' && (options.shown?.value ?? true),
                            isRenderActive: options.shown?.value ?? true,
                            isTabTransitionBusy: false,
                            isWorkspaceLayoutResizing: false,
                            splitCacheSession: null,
                            startSection: 'recent',
                            documentSession,
                        }),
                    ),
                ];
            },
        }),
    );
    if (options.detachDocumentView) {
        app.provide(documentViewDetachKey, options.detachDocumentView);
    }
    cast<{ _context: { components: unknown } }>(app)._context.components = new Proxy(
        {},
        {
            get: () => designSystemStub,
            has: () => true,
        },
    );
    // The workspace teleports its status bar (and Scan Cleanup its toolbar) into
    // app-owned host elements, so they render only when those targets exist.
    for (const hostId of ['editor-global-toolbar-host', 'editor-global-status-host']) {
        const teleportTarget = document.createElement('div');
        teleportTarget.id = hostId;
        document.body.append(teleportTarget);
        teleportTargets.push(teleportTarget);
    }
    const host = document.createElement('div');
    document.body.append(host);
    // Register cleanup before mounting so a failed or timed-out mount cannot
    // leave a workspace rendering into the next case.
    mountedApp = app;
    mountedHost = host;
    app.mount(host);
    // The viewer chassis is an async chunk the shell requests while mounting.
    // Settling it here keeps its import from resolving after the environment
    // has been torn down.
    await workspaceViewerChunkLoaders.chassis();
    await nextTick();
    const expose = documentView.mountedWorkspace.value;
    if (!expose) {
        throw new Error('DocumentWorkspace never attached to its tab controller.');
    }
    readerToolbar = expose.readerToolbar;
    if (options.openSurfaceDocument) {
        await vi.waitFor(() => expect(surfaceRenders.openSurface).not.toBeNull());
        for (const surface of surfaceRenders.openSurfaces.values()) {
            surface.begin({
                documentId: options.openSurfaceDocument,
                documentRevision: 'revision:test-navigation',
            });
        }
        await nextTick();
    }
    return {
        expose,
        documentSession,
        presentPendingOpen: async () => {
            pendingPresentation.resolve({ status: 'presented' });
            await pendingOpen?.finished;
        },
        documentContext: registry!.get(documentSession)!,
    };
}

describe('DocumentWorkspace navigation command', () => {
    it('reopens its assigned document when Retry mounts a shown workspace after a failure', async () => {
        const path = requireDocumentRef('/tmp/assigned.pdf');
        const workspace = await mountDocumentWorkspace({ failedAssignedPath: path });

        expect(workspace.documentSession.snapshot.value.activeTransaction).toMatchObject({
            kind: 'restore',
            target: { originalPath: path },
        });
    });

    it.each([false, true])(
        'keeps each pre-save reading point after the old presentation clears (late revision: %s)',
        async (lateRevision) => {
            const path = requireDocumentRef('/tmp/shared.pdf');
            const workspace = await mountDocumentWorkspace({
                pendingDocumentPath: path,
                openSurfaceDocument: path,
                linkedSecondView: true,
            });
            const source = {
                kind: 'path' as const,
                path,
                size: 400,
            };
            workspace.documentContext.file.pdfSrc.value = source;
            await workspace.presentPendingOpen();
            for (const view of surfaceRenders.presentations.values()) {
                view.presentDocument();
            }
            await nextTick();
            const anchors = [...surfaceRenders.presentations.values()].map((view) => view.captureReadingAnchor());

            workspace.documentContext.file.publishPdfSource({ ...source }, 'adopt');
            for (const view of surfaceRenders.presentations.values()) {
                view.clearPresentedDocument();
                expect(view.captureReadingAnchor()).toBeNull();
            }
            const revision = lateRevision ? 'revision:saved' : 'revision:test-navigation';
            if (lateRevision) {
                workspace.documentContext.file.documentRevisionInfo.value = {
                    version: 1,
                    token: requireDocumentRevisionToken(revision),
                    documentRef: path,
                    authority: 'electron-working-copy',
                    contentRevision: 1,
                    mintedAt: requireEpochMs(1),
                };
            }
            for (const [index, surface] of [...surfaceRenders.openSurfaces.values()].entries()) {
                surface.acquireSource(
                    {
                        documentId: path,
                        documentRevision: revision,
                    },
                    surface.snapshot.value.generation,
                );
                expect(surface.snapshot.value.identity?.documentRevision).toBe(revision);
                expect(surface.navigationTicket.value?.request).toMatchObject({
                    source: 'restore',
                    target: {
                        kind: 'page',
                        page: anchors[index]!.page,
                        anchor: anchors[index],
                    },
                });
            }
            await nextTick();
            expect(readToolbarNavigationTicket()?.request.target).toMatchObject({ anchor: anchors[0] });
        },
    );

    it('keeps ready open surfaces committed when adopting a preserved same-path save', async () => {
        const path = requireDocumentRef('/tmp/shared-preserved.pdf');
        const workspace = await mountDocumentWorkspace({
            pendingDocumentPath: path,
            openSurfaceDocument: path,
            linkedSecondView: true,
        });
        const source = {
            kind: 'path' as const,
            path,
            size: 400,
            revision: requireDocumentRevisionToken('revision:before-save'),
        };
        workspace.documentContext.file.pdfSrc.value = source;
        await workspace.presentPendingOpen();
        const readyGenerations: number[] = [];
        for (const surface of surfaceRenders.openSurfaces.values()) {
            const generation = surface.begin({
                documentId: path,
                documentRevision: 'revision:before-save',
            });
            surface.metadataReady(5);
            surface.commitGeometry(generation, { width: 612, height: 792, margin: 16 });
            const fence = surface.createRenderFence({
                generation,
                documentRevision: 'revision:before-save',
                renderVersion: 1,
                requestId: 1,
                pageNumber: 1,
            })!;
            surface.commitCanvas(fence);
            surface.commitViewport({
                generation,
                documentRevision: 'revision:before-save',
                viewportIntentId: fence.viewportIntentId,
                documentGeometryRevision: 1,
                interactionEpoch: 0,
                pageNumber: 1,
                left: 0,
                top: 280,
            });
            expect(surface.markReady(fence)).toBe(true);
            readyGenerations.push(generation);
        }
        await nextTick();

        workspace.documentContext.file.documentRevisionInfo.value = {
            version: 1,
            token: requireDocumentRevisionToken('revision:after-save'),
            documentRef: path,
            authority: 'electron-working-copy',
            contentRevision: 2,
            mintedAt: requireEpochMs(2),
        };
        workspace.documentContext.file.publishPdfSource(
            {
                ...source,
                size: 440,
                revision: requireDocumentRevisionToken('revision:after-save'),
            },
            'adopt-preserved',
        );

        for (const [index, surface] of [...surfaceRenders.openSurfaces.values()].entries()) {
            expect(surface.snapshot.value).toMatchObject({
                generation: readyGenerations[index],
                phase: 'ready',
                presentation: 'committed',
            });
        }
    });

    it('leaves page-mutation navigation in charge of a source reload outside saving', async () => {
        const path = requireDocumentRef('/tmp/mutation.pdf');
        const workspace = await mountDocumentWorkspace({
            pendingDocumentPath: path,
            openSurfaceDocument: path,
        });
        const source = {
            kind: 'path' as const,
            path,
            size: 400,
        };
        workspace.documentContext.file.pdfSrc.value = source;
        await workspace.presentPendingOpen();
        for (const view of surfaceRenders.presentations.values()) {
            view.presentDocument();
        }
        await nextTick();
        workspace.expose.handleGoToPage(4);
        workspace.documentContext.file.pdfSrc.value = { ...source };
        await nextTick();
        expect(readToolbarNavigationTicket()?.request.target).toEqual({
            kind: 'page',
            page: 4,
        });
    });

    it.each<['page-operation' | 'ocr-apply', 'nothing' | 'save' | 'save-as']>([
        ['page-operation', 'nothing'],
        ['ocr-apply', 'save-as'],
    ])('keeps the page a %s places when %s waits behind it', async (kind, queuedSave) => {
        const path = requireDocumentRef('/tmp/queued-save.pdf');
        const workspace = await mountDocumentWorkspace({
            pendingDocumentPath: path,
            openSurfaceDocument: path,
        });
        const source = {
            kind: 'path' as const,
            path,
            size: 400,
        };
        const file = workspace.documentContext.file;
        file.pdfSrc.value = source;
        file.workingCopyPath.value = path;
        file.originalPath.value = path;
        file.isDirty.value = true;
        await workspace.presentPendingOpen();
        for (const view of surfaceRenders.presentations.values()) {
            view.presentDocument();
        }
        await nextTick();

        let releaseOperation!: () => void;
        const gate = new Promise<void>((resolve) => {
            releaseOperation = resolve;
        });
        const operation = workspace.documentSession.operationLease.runExclusive(kind, () => gate);
        await vi.waitFor(() => expect(workspace.documentSession.operationLease.activeKind.value).toBe(kind));
        const { saveService } = workspace.documentContext;
        const save = queuedSave === 'save-as' ? saveService.handleSaveAs() : queuedSave === 'save' ? saveService.handleSave() : null;
        try {
            // The queued save joins the operation lease within the next microtask.
            await nextTick();
            workspace.expose.handleGoToPage(4);
            file.pdfSrc.value = { ...source };
            await nextTick();
            expect(readToolbarNavigationTicket()?.request.target).toEqual({
                kind: 'page',
                page: 4,
            });
        } finally {
            releaseOperation();
            await operation;
            await save?.catch(() => false);
        }
    });

    it('#1608 tells the user when closing the document cannot discard its Scan Cleanup settings', async () => {
        const messages: string[] = [];
        vi.stubGlobal('useToast', () => ({
            add: (notice: { title: string; description?: string }) => {
                messages.push([notice.title, notice.description].filter(Boolean).join(' '));
            },
            remove: vi.fn(),
        }));
        const path = requireDocumentRef('/tmp/cleanup.pdf');
        const write = vi.spyOn(localStorage, 'setItem');
        try {
            const workspace = await mountDocumentWorkspace({
                pendingDocumentPath: path,
                openSurfaceDocument: path,
            });
            workspace.documentContext.file.originalPath.value = path;
            write.mockImplementation(() => {
                throw new DOMException('Preference disk full', 'QuotaExceededError');
            });

            await expect(workspace.documentSession.close({})).resolves.toBe(true);
            // Wait behind the real preference write in the existing storage lock.
            await runBrowserLock('__evb_scan_cleanup_preferences_storage_lock__', async () => undefined);
            expect(messages.join(' ')).toMatch(/cleanup|settings|preferences/i);
        } finally {
            write.mockRestore();
            vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
        }
    });

    it('shares one revision stream between the toolbar and the rest of the workspace', async () => {
        const workspace = await mountDocumentWorkspace({ openSurfaceDocument: requireDocumentRef('/tmp/navigation.pdf') });
        const toolbarGoToPage = cast<(page: number, options?: IScrollToPageOptions) => void>(readReaderToolbar().listeners['go-to-page']);
        const navigationOptions: IScrollToPageOptions = {
            navigationSource: 'annotation',
            markerRect: {
                left: 0.25,
                top: 0.7,
                width: 0.2,
                height: 0.1,
            },
        };

        workspace.expose.handleGoToPage(4);
        await nextTick();
        toolbarGoToPage(9, navigationOptions);
        await nextTick();

        // The shared surface retains one current ticket, so a newer publisher
        // replaces the toolbar's target and source atomically.
        expect(readToolbarNavigationTicket()?.request).toMatchObject({
            target: {
                kind: 'rect',
                page: 9,
            },
            source: 'annotation',
        });
    });

    it('opens another file in a document of its own while a hidden tab still views this one', async () => {
        const detachDocumentView = vi.fn<TDocumentViewDetach>(async () => {});
        const workspace = await mountDocumentWorkspace({
            openSurfaceDocument: requireDocumentRef('/tmp/shared.pdf'),
            hiddenSecondView: true,
            detachDocumentView,
        });

        await workspace.expose.handleOpenFileDirectWithPersist(requireDocumentRef('/tmp/other.pdf'));

        // The view leaves the shared document; the document itself opens nothing.
        expect(detachDocumentView).toHaveBeenCalledWith('tab-1', expect.any(Function));
        expect(workspace.documentSession.snapshot.value.activeTransaction).toBeNull();
        expect(workspace.documentSession.snapshot.value.identity.originalPath).toBeNull();
    });

    it.each([
        ['handleZoomIn', 1.5],
        ['handleZoomIn', 10],
        ['handleFitHeight', 1.5],
    ] as const)(
        "lets the reader's %s at scale %s outrank a restored place, which a restored view does not",
        async (command, zoom) => {
            const workspace = await mountDocumentWorkspace({
                pendingDocumentPath: requireDocumentRef('/tmp/shared.pdf'),
                openSurfaceDocument: requireDocumentRef('/tmp/shared.pdf'),
            });
            const reader = workspace.expose.followReader!();

            workspace.expose.restoreViewState({
                currentPage: null,
                zoom,
                zoomMode: 'custom',
                continuousScroll: false,
                viewMode: 'facing',
                viewRotation: 90,
            });
            expect(reader.moved()).toBe(false);
            expect(workspace.expose.getToolbarSnapshot().zoom).toBe(zoom);

            workspace.expose[command]();
            expect(reader.moved()).toBe(true);
            reader.finish();
        },
        120_000,
    );

    describe('following the reader of an open across the viewer routing', () => {
        // The workspace routes its viewer through the PDF or the DjVu slot as
        // the source changes, clearing and re-binding them while the same
        // chassis, with its interaction count, stays mounted. The routing is
        // driven here directly, before the workspace re-renders and re-binds.
        async function mountFollowedView() {
            surfaceRenders.interactionEpoch.value = 3;
            const { documentContext, expose } = await mountDocumentWorkspace();
            const view = cast<{
                pdfViewerRef: { value: unknown };
                djvuViewerRef: { value: unknown };
                documentViewerRef: { value: unknown };
            }>(documentContext.views.soleView.value!.view);
            await vi.waitFor(() => expect(view.documentViewerRef.value).not.toBeNull());
            const chassis = view.documentViewerRef.value;
            const reader = expose.followReader!();
            const routeAway = () => {
                view.pdfViewerRef.value = null;
                view.djvuViewerRef.value = null;
            };
            return {
                view,
                chassis,
                reader,
                routeAway,
                routeTo: (viewer: unknown) => {
                    view.djvuViewerRef.value = viewer;
                },
            };
        }

        it('keeps a reader who has not moved unmoved when the same chassis is routed away and back', async () => {
            const followed = await mountFollowedView();

            followed.routeAway();
            expect(followed.view.documentViewerRef.value).toBeNull();
            followed.routeTo(followed.chassis);
            expect(followed.reader.moved()).toBe(false);

            surfaceRenders.interactionEpoch.value = 4;
            expect(followed.reader.moved()).toBe(true);
            followed.reader.finish();
        });
    });

    it('ends a normal open whose admission throws as a failed open ends: its view takes no later reading seed', async () => {
        const { documentContext, documentSession, expose } = await mountDocumentWorkspace();
        const { zoom: zoomBefore, zoomMode: zoomModeBefore } = expose.getToolbarSnapshot();
        recentReadingViews.readingView.mockResolvedValue({
            currentPage: 27,
            pageCount: 40,
            zoom: 1.85,
            zoomMode: 'custom',
            viewMode: 'single',
            continuousScroll: true,
            viewRotation: 0,
        });

        await expect(
            documentContext.views.runDocumentOpen(
                documentContext.views.soleView.value,
                {
                    kind: 'open',
                    target: {
                        fileName: 'remembered.pdf',
                        originalPath: requireDocumentRef('/tmp/remembered.pdf'),
                    },
                },
                () => Promise.reject(new Error('admission refused')),
            ),
        ).rejects.toThrow('admission refused');
        // A late source admission for the open that ended reaches no open.
        await seedOpeningSource(documentSession, requireDocumentRef('/tmp/remembered-working.pdf'), () => Promise.resolve(40), false);

        await nextTick();
        expect(expose.getToolbarSnapshot()).toMatchObject({
            zoom: zoomBefore,
            zoomMode: zoomModeBefore,
        });
    });

    it.each(['fails while hidden', 'is shown again and paints'])(
        'keeps a page-source open switched away before its first visual until its view %s',
        async (ending) => {
            const shown = ref(true);
            const { documentContext, documentSession } = await mountDocumentWorkspace({ shown });
            const path = requireDocumentRef('/tmp/book.djvu');
            let settled: boolean | 'pending' = 'pending';
            void documentContext.views
                .runDocumentOpen(
                    documentContext.views.soleView.value,
                    {
                        kind: 'open',
                        target: {
                            fileName: 'book.djvu',
                            originalPath: path,
                            isDjvu: true,
                        },
                    },
                    async () => ({
                        status: 'opened',
                        result: {
                            kind: 'djvu',
                            originalPath: path,
                            workingPath: '',
                        },
                        presentation: null,
                    }),
                )
                .then((opened) => {
                    settled = opened;
                });
            await vi.waitFor(() => expect(documentSession.snapshot.value.phase).toBe('opening'));
            shown.value = false;
            await nextTick();
            await new Promise<void>((resolve) => setImmediate(resolve));
            expect(settled, 'a hidden view has not shown the first page yet').toBe('pending');

            if (ending === 'fails while hidden') {
                documentContext.file.pdfError.value = 'The first page could not be shown.';
                await vi.waitFor(() => expect(settled).toBe(false));
                return;
            }
            shown.value = true;
            await nextTick();
            await new Promise<void>((resolve) => setImmediate(resolve));
            expect(settled).toBe('pending');
            const surface = surfaceRenders.openSurfaces.get('tab-1')!;
            const generation = surface.begin({
                documentId: path,
                documentRevision: 'revision-1',
            });
            surface.commitGeometry(generation, {
                width: 612,
                height: 792,
                margin: 20,
            });
            const fence = surface.createRenderFence({
                generation,
                documentRevision: 'revision-1',
                renderVersion: 1,
                requestId: 1,
                pageNumber: 1,
            })!;
            surface.commitCanvas(fence);
            surface.commitViewport({
                generation,
                documentRevision: 'revision-1',
                viewportIntentId: fence.viewportIntentId,
                documentGeometryRevision: 1,
                interactionEpoch: 0,
                pageNumber: 1,
                left: 0,
                top: 0,
            });
            expect(surface.markReady(fence)).toBe(true);
            await vi.waitFor(() => expect(settled).toBe(true));
            expect(documentSession.snapshot.value.phase).toBe('presented');
        },
    );

    it.each([['failed', false]] as const)('ends a generated open by its source job, without a paint: %s', async (job, opened) => {
        const { documentContext, documentSession } = await mountDocumentWorkspace();
        const path = requireDocumentRef('/tmp/combined.pdf');

        await expect(
            documentContext.views.runDocumentOpen(
                documentContext.views.soleView.value,
                {
                    kind: 'open',
                    target: {
                        fileName: 'combined.pdf',
                        originalPath: path,
                    },
                    acceptDocumentWithoutVisual: true,
                },
                async () => ({
                    status: 'opened',
                    result: {
                        kind: 'pdf',
                        originalPath: path,
                        workingPath: path,
                        isGenerated: true,
                    },
                    presentation: Promise.resolve(
                        job === 'failed'
                            ? {
                                  status: 'failed',
                                  error: new Error('The combined PDF did not load.'),
                              }
                            : { status: 'presented' },
                    ),
                }),
            ),
        ).resolves.toBe(opened);
        expect(documentSession.snapshot.value.activeTransaction).toBeNull();
    });

    it('keeps reader paging shortcuts inactive while Scan Cleanup is open, and restores them after closing', async () => {
        const shown = ref(true);
        const path = requireDocumentRef('/tmp/scan-cleanup-keys.pdf');
        stubPageCount.value = 4;
        const workspace = await mountDocumentWorkspace({
            pendingDocumentPath: path,
            openSurfaceDocument: path,
            shown,
        });
        workspace.documentContext.file.pdfSrc.value = {
            kind: 'path',
            path,
            size: 400,
        };
        await workspace.presentPendingOpen();
        workspace.expose.handleGoToPage(2);
        await nextTick();
        expect(readToolbarNavigationTicket()?.request.target).toEqual({
            kind: 'page',
            page: 2,
        });

        const dispatchKey = (key: string) => {
            const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
            document.body.dispatchEvent(event);
            return event;
        };

        const openScanCleanup = cast<() => void>(readReaderToolbar().listeners['open-scan-cleanup']);
        openScanCleanup();
        await vi.waitFor(() => expect(document.querySelector('.scan-cleanup-done-stub')).not.toBeNull());

        const leakedEnd = dispatchKey('End');
        await nextTick();
        expect(readToolbarNavigationTicket()?.request.target).toEqual({
            kind: 'page',
            page: 2,
        });
        expect(leakedEnd.defaultPrevented).toBe(false);

        // Closing Scan Cleanup returns to the reader, where End navigates again.
        cast<HTMLButtonElement>(document.querySelector('.scan-cleanup-done-stub')).click();
        await nextTick();
        expect(document.querySelector('.scan-cleanup-workspace-stub')).toBeNull();

        const readerEnd = dispatchKey('End');
        await nextTick();
        expect(readerEnd.defaultPrevented).toBe(true);
        expect(readToolbarNavigationTicket()?.request.target).toEqual({
            kind: 'page',
            page: 4,
        });

        // Existing inactive-tab and tab-transfer shortcut gates stay intact in reader mode.
        shown.value = false;
        await nextTick();
        const inactiveHome = dispatchKey('Home');
        await nextTick();
        expect(inactiveHome.defaultPrevented).toBe(false);
        expect(readToolbarNavigationTicket()?.request.target).toEqual({
            kind: 'page',
            page: 4,
        });

        shown.value = true;
        await nextTick();
        let releaseMove!: () => void;
        const moveGate = new Promise<void>((resolve) => {
            releaseMove = resolve;
        });
        const move = workspace.documentSession.operationLease.runExclusive('tab-transfer', () => moveGate);
        try {
            await vi.waitFor(() => expect(workspace.documentContext.isMoving.value).toBe(true));
            const movingHome = dispatchKey('Home');
            await nextTick();
            expect(movingHome.defaultPrevented).toBe(false);
            expect(readToolbarNavigationTicket()?.request.target).toEqual({
                kind: 'page',
                page: 4,
            });
        } finally {
            releaseMove();
            await move;
        }

        const settledHome = dispatchKey('Home');
        await nextTick();
        expect(settledHome.defaultPrevented).toBe(true);
        expect(readToolbarNavigationTicket()?.request.target).toEqual({
            kind: 'page',
            page: 1,
        });
    });

    it('settles a restored open without waiting for reader paint while Scan Cleanup owns the surface', async () => {
        const path = requireDocumentRef('/tmp/scan-cleanup-restore.pdf');
        const { documentContext, documentSession } = await mountDocumentWorkspace();
        const view = documentSession.getView('tab-1')!;
        view.applyViewState({
            ...view.viewState.value,
            surfaceMode: 'scan-cleanup',
        });
        await nextTick();

        await expect(
            documentContext.views.runDocumentOpen(
                documentContext.views.soleView.value,
                {
                    kind: 'restore',
                    target: {
                        fileName: 'scan-cleanup-restore.pdf',
                        originalPath: path,
                    },
                },
                async () => ({
                    status: 'opened',
                    result: {
                        kind: 'pdf',
                        originalPath: path,
                        workingPath: path,
                    },
                    presentation: Promise.resolve({ status: 'presented' }),
                }),
            ),
        ).resolves.toBe(true);

        expect(documentSession.snapshot.value.phase).toBe('presented');
        expect(documentSession.snapshot.value.activeTransaction).toBeNull();
    });
});
