// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { createApp, nextTick, ref, shallowRef } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import { usePdfViewerSaveTransaction } from '@app/modules/pdf-viewer/runtime/save/usePdfViewerSaveTransaction';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { requirePageIndex } from '@contracts/pageNumbers';
import { useWorkspaceSplitPayload } from '@app/modules/workspace-shell/composables/useWorkspaceSplitPayload';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createDocumentContext } from '@app/modules/workspace-shell/documentContext';
import type { IDocumentViewPort } from '@app/modules/workspace-shell/document-sessions/createDocumentViews';
import { createDocumentOpenSurfaceSession } from '@app/modules/document-viewer/public/openSurface';
import { cast } from '@tests/helpers/cast';
import * as pageOpsHandlers from '@app/modules/workspace-shell/composables/usePageOpsHandlers';
import { useWorkspaceViewerShellState } from '@app/modules/workspace-shell/composables/useWorkspaceViewerShellState';

describe('linked document views', () => {
    it.each(['left', 'right'])('invalidates thumbnail state in every linked view when %s is active', async (activeTab) => {
        vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
        vi.stubGlobal('useToast', () => ({
            add: vi.fn(),
            remove: vi.fn(),
            update: vi.fn(),
        }));
        const nuxtState = new Map<string, unknown>();
        vi.stubGlobal('useState', (key: string, initialValue?: () => unknown) => {
            if (!nuxtState.has(key)) {
                nuxtState.set(key, shallowRef(initialValue?.()));
            }
            return nuxtState.get(key);
        });
        vi.stubGlobal('useCookie', (_key: string, options?: { default?: () => unknown }) => shallowRef(options?.default?.() ?? null));
        vi.stubGlobal('useRuntimeConfig', () => ({
            public: {
                analyticsEnabled: false,
                landingUrl: '',
                siteUrl: '',
            },
        }));
        vi.stubGlobal('useRoute', () => ({ path: '/' }));
        onTestFinished(() => {
            vi.unstubAllGlobals();
            vi.restoreAllMocks();
        });

        // Exercise the document's page-operation boundary and observe the real
        // per-view state consumed by thumbnail rails, without mocking the views.
        let invalidate!: pageOpsHandlers.IPageOpsHandlersDeps['invalidateThumbnailPages'];
        const createPageOpsHandlers = pageOpsHandlers.usePageOpsHandlers;
        vi.spyOn(pageOpsHandlers, 'usePageOpsHandlers').mockImplementation((deps) => {
            invalidate = deps.invalidateThumbnailPages;
            return createPageOpsHandlers(deps);
        });
        const controller = createWorkspaceDocumentController({ tabId: 'left' });
        controller.addView('right');
        let context!: ReturnType<typeof createDocumentContext>;
        const states: Array<ReturnType<typeof useWorkspaceViewerShellState>> = [];
        let detachPeer!: () => void;
        const app = createApp({
            setup() {
                context = createDocumentContext({ controller });
                for (const tabId of ['left', 'right']) {
                    const view = useWorkspaceViewerShellState(null, createDocumentOpenSurfaceSession());
                    view.djvuViewerRef.value = {
                        getViewerContainer: () => null,
                        scrollToPage: () => undefined,
                        getPageCount: () => 5,
                    };
                    view.setSelectedThumbnailPages([tabId === 'left' ? 1 : 5]);
                    states.push(view);
                    const detach = context.views.attachView(
                        cast<IDocumentViewPort>({
                            tabId,
                            isActive: ref(tabId === activeTab),
                            openSurface: createDocumentOpenSurfaceSession(),
                            view,
                            search: {
                                resetSearchCache: vi.fn(),
                                closeSearch: vi.fn(),
                            },
                            navigation: {
                                canUndo: ref(false),
                                canRedo: ref(false),
                            },
                            pageContextMenu: { closePageContextMenu: vi.fn() },
                            closeAnnotationContextMenu: vi.fn(),
                            annotationTool: ref('none'),
                        }),
                    );
                    if (tabId !== activeTab) {
                        detachPeer = detach;
                    }
                }
                return () => null;
            },
        });
        const host = document.createElement('div');
        document.body.append(host);
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });
        await nextTick();

        for (const rotationOnly of [false, true]) {
            invalidate([2, 4], 'revision-after-crop', { rotationOnly });
            for (const view of states) {
                expect(view.thumbnailInvalidationRequest.value).toEqual({
                    id: rotationOnly ? 2 : 1,
                    pages: [2, 4],
                    expectedDocumentRevision: 'revision-after-crop',
                    ...(rotationOnly ? { rotationOnly: true } : {}),
                });
            }
        }
        expect(states.map((view) => view.selectedThumbnailPages.value)).toEqual([[1], [5]]);
        detachPeer();
        invalidate([3]);
        expect(states.find((_view, index) => ['left', 'right'][index] === activeTab)?.thumbnailInvalidationRequest.value).toEqual({
            id: 3,
            pages: [3],
        });
        expect(states.find((_view, index) => ['left', 'right'][index] !== activeTab)?.thumbnailInvalidationRequest.value?.id).toBe(2);
    });

    it('keeps unsaved edits when the split snapshot cannot be written', async () => {
        const application = new AnnotationApplication('split-refusal');
        application.store.replaceFromDocument([], []);
        application.store.createNote(
            cast({
                kind: 'note',
                identity: { id: asAnnotationId('unsaved-note') },
                pageIndex: requirePageIndex(0),
                revision: 0,
                persistedRevision: -1,
                deleted: false,
                createdAt: null,
                modifiedAt: null,
                author: null,
                contents: 'Accepted unsaved note',
                color: '#ffff00',
                open: false,
                position: {
                    left: 0.1,
                    top: 0.1,
                    width: 0.03,
                    height: 0.03,
                },
            }),
        );
        const transaction = usePdfViewerSaveTransaction({ annotationApplication: shallowRef(application) });
        const original = new TextEncoder().encode('%PDF-original-without-the-note');
        const split = useWorkspaceSplitPayload(
            cast({
                pdfSrc: shallowRef(new Blob([original])),
                pdfData: shallowRef(original),
                workingCopyPath: ref(requireDocumentRef('browser://documents/work.pdf')),
                originalPath: ref(requireDocumentRef('/source.pdf')),
                documentRevisionToken: ref('revision-1'),
                hasPendingTabChanges: ref(true),
                requiresSaveAsOnFirstSave: ref(false),
                isDjvuMode: ref(false),
                djvuSourcePath: ref(null),
                totalPages: ref(1),
                fileName: ref('source.pdf'),
                pdfViewerRef: shallowRef({ runSaveTransaction: transaction.runSaveTransaction }),
                // No native writer: the transaction refuses to materialize the note.
                getNativeSaveTransactionOptions: () => ({
                    nativeCapabilities: {
                        hasNativePdfMutationCapability: false,
                        canPersistNativeMetadataMutations: false,
                    },
                    dirtyState: {
                        annotationDirty: true,
                        hasAnnotationChanges: true,
                        shapeStateDirty: false,
                    },
                    documentStructure: {
                        pageLabelsDirty: false,
                        pageLabelRanges: [],
                        bookmarksDirty: false,
                        bookmarkItems: [],
                        untitledBookmarkLabel: 'Untitled',
                        totalPages: 1,
                    },
                }),
            }),
        );

        await expect(split.captureSplitPayload(1)).rejects.toMatchObject({ name: 'NativePdfSaveRequiredError' });
        expect(application.store.hasChangesSinceSavedBaseline()).toBe(true);
    });
});

it('#1608 reports a failed split reading-position restore', async () => {
    const messages: string[] = [];
    vi.stubGlobal('useToast', () => ({
        add: (notice: { title: string; description?: string }) => {
            messages.push([notice.title, notice.description].filter(Boolean).join(' '));
        },
    }));
    const page = ref(1);
    const split = useWorkspaceSplitPayload(
        cast<Parameters<typeof useWorkspaceSplitPayload>[0]>({
            totalPages: ref(12),
            originalPath: ref(requireDocumentRef('/docs/a.pdf')),
            prepareViewReload: () => ({ promise: Promise.reject(new Error('Reading-position staging failed')), cancel: () => {} }),
            openFileWithViewerLifecycle: async () => ({ status: 'opened' }),
        }),
    );
    try {
        await split.restoreSplitPayload(
            cast<Parameters<typeof split.restoreSplitPayload>[0]>({
                view: {
                    totalPages: ref(12),
                    currentPage: page,
                    pdfViewerRef: ref(null),
                },
            }),
            {
                kind: 'pdfSnapshot',
                snapshotPath: requireDocumentRef('/work/a.pdf'),
                fileName: 'a.pdf',
                isDirty: false,
                originalPath: requireDocumentRef('/docs/a.pdf'),
                currentPage: 7,
                totalPages: 12,
            },
        );
        expect(page.value).toBe(1);
        expect(messages.join(' ')).toMatch(/restore|position|transfer/i);
    } finally {
        vi.unstubAllGlobals();
    }
});

beforeEach(() => {
    vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
});
