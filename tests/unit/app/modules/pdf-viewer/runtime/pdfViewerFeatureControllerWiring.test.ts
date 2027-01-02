// @vitest-environment happy-dom

import { afterAll, afterEach, describe, expect, it, vi } from 'vitest';
import { computed, createApp, defineComponent, effectScope, h, nextTick, ref, shallowRef, watch } from 'vue';
import { usePdfCropSelection } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCropSelection';
import { useWorkspaceViewerShellState } from '@app/modules/workspace-shell/composables/useWorkspaceViewerShellState';
import { hasAnnotationChanges } from '@app/modules/workspace-shell/annotations/hasAnnotationChanges';
import { useWorkspaceSaveService } from '@app/modules/workspace-shell/composables/file-operations/useWorkspaceSaveService';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { cast } from '@tests/helpers/cast';
import { usePdfViewerFeatureController } from '@app/modules/pdf-viewer/runtime/usePdfViewerFeatureController';
import {
    createPdfDocumentAnnotations,
    pdfDocumentAnnotationsKey,
} from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import { createPdfDocumentSessionSlot, pdfDocumentSessionSlotKey } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';
import { createDocumentViewerRuntime } from '@app/modules/document-viewer/runtime/documentViewerRuntime';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import type { TDocumentPageSourceKind } from '@app/modules/document-viewer/source/documentPageSource';
import type { IDocumentWheelInteraction } from '@app/modules/document-viewer/input/documentWheelInteraction';
import type { IPdfViewerEmit, IPdfViewerProps } from '@app/modules/pdf-viewer/runtime/contracts/pdfViewerComponent.types';
import type { IPdfImagePlacementDraft } from '@app/types/pdfImagePlacement';
import type { IPdfDocument } from '@app/types/pdfDocument';
import type { IPdfViewerSaveTransactionResult } from '@app/modules/pdf-viewer/public/save';

// Nuxt supplies these globals when the renderer owns its failure presenter.
vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
afterAll(() => vi.unstubAllGlobals());

type TFeatureController = ReturnType<typeof usePdfViewerFeatureController>;

function createWheelInteraction(
    intent: IDocumentWheelInteraction['intent'],
    deltaPx: number,
    timeStamp = 0,
): IDocumentWheelInteraction & { event: { preventDefault: ReturnType<typeof vi.fn> } } {
    const preventDefault = vi.fn();
    return {
        deltaPx,
        intent,
        event: {
            cancelable: true,
            clientX: 120,
            clientY: 240,
            defaultPrevented: false,
            deltaX: 0,
            deltaY: deltaPx,
            timeStamp,
            preventDefault,
        },
    };
}

const mountedControllers: Array<() => void> = [];

afterEach(() => {
    mountedControllers.splice(0).forEach((dispose) => dispose());
});

function mountFeatureController(props: Partial<IPdfViewerProps> = {}) {
    const emitted: Array<[string, ...unknown[]]> = [];
    const emit = ((event: string, ...args: unknown[]) => {
        emitted.push([event, ...args]);
    }) as IPdfViewerEmit;
    const chassisAuthority = createDocumentViewerRuntime(ref<TDocumentPageSourceKind>('pdf'));
    let controller: TFeatureController | null = null;
    const owner = useWorkspaceViewerShellState(null, chassisAuthority.openSurface);
    const isAnySaving = ref(props.isAnySaving ?? false);
    const viewerProps: IPdfViewerProps = {
        src: null,
        zoom: owner.zoomAccess,
        ...props,
        get isAnySaving() {
            return isAnySaving.value;
        },
    };
    const app = createApp(
        defineComponent({
            setup() {
                controller = usePdfViewerFeatureController(viewerProps, emit, chassisAuthority);
                return () => h('div');
            },
        }),
    );
    // The slot's scope belongs to the document in production; here the test
    // owns that document scope and stops it with the mount.
    const documentScope = effectScope();
    const slot = documentScope.run(() => createPdfDocumentSessionSlot({ src: computed(() => viewerProps.src) }))!;
    const annotations = documentScope.run(() =>
        createPdfDocumentAnnotations({
            workingCopyPath: computed(() => viewerProps.workingCopyPath ?? null),
            source: computed(() => viewerProps.src),
            documentRevisionToken: computed(() => viewerProps.documentRevisionToken ?? null),
            isSaving: computed(() => viewerProps.isAnySaving === true),
        }),
    )!;
    app.provide(pdfDocumentSessionSlotKey, slot);
    app.provide(pdfDocumentAnnotationsKey, annotations);
    const host = document.createElement('div');
    document.body.append(host);
    app.mount(host);
    if (!controller) {
        throw new Error('The feature controller did not construct.');
    }
    mountedControllers.push(() => {
        app.unmount();
        documentScope.stop();
        host.remove();
    });
    return {
        annotations,
        chassisAuthority,
        controller: controller as TFeatureController,
        emitted,
        isAnySaving,
        slot,
        zoom: owner.zoomAccess,
    };
}

function pendingStampDraft(): IPdfImagePlacementDraft {
    return {
        stableKey: 'placed-image-pending-save',
        viewRotation: 0,
        pageNumber: 1,
        x: 0.2,
        y: 0.2,
        width: 0.25,
        height: 0.125,
        rotationDegrees: 0,
        previewUrl: '',
        fileName: 'stamp.png',
        mimeType: 'image/png',
        bytes: Uint8Array.of(1, 2, 3),
        sourceFrameCount: 1,
        sourcePixelWidth: 2,
        sourcePixelHeight: 1,
    };
}

describe('usePdfViewerFeatureController wiring', () => {
    it('survives a page number past the safe integer range', () => {
        const harness = mountFeatureController();

        // The public scrollToPage takes a plain number, so a caller can hand over
        // a finite page that is not a safe integer. requirePageNumber rejects one,
        // and branding it without a cap threw that RangeError at the caller.
        expect(() => harness.controller.pdfViewerPublicApi.scrollToPage(Number.MAX_SAFE_INTEGER * 4)).not.toThrow();
    });

    it('routes a modifier wheel packet into the zoom path', () => {
        const harness = mountFeatureController({ src: new Blob([], { type: 'application/pdf' }) });
        harness.controller.handleViewerContainerRef(document.createElement('div'));
        const interaction = createWheelInteraction('zoom', -120);

        harness.controller.handleViewerWheel(interaction);

        expect(interaction.event.preventDefault).toHaveBeenCalledTimes(1);
        const zoomUpdate = harness.zoom.state;
        expect(zoomUpdate).toEqual({
            kind: 'custom',
            scale: expect.any(Number),
        });
        expect(zoomUpdate.kind === 'custom' && zoomUpdate.scale).toBeGreaterThan(1);
    });

    it('counts an unplaced picture as unsaved and finalizes it during Save before writing', async () => {
        const workingPath = requireDocumentRef('browser://documents/work.pdf');
        const revision = requireDocumentRevisionToken('rev-1');
        const harness = mountFeatureController({
            workingCopyPath: workingPath,
            documentRevisionToken: revision,
            isAnySaving: false,
        });
        const loadedDocument = cast<IPdfDocument>({ numPages: 1 });
        harness.slot.session.value!.loadState.value = {
            status: 'ready',
            version: 1,
            document: loadedDocument,
            source: new Blob(['%PDF-1.7'], { type: 'application/pdf' }),
        };
        harness.slot.session.value!.numPages.value = 1;
        harness.slot.session.value!.pageMetrics.value = [
            {
                width: 600,
                height: 800,
                rotation: 0,
            },
        ];

        const isSaving = ref(false);
        const isSavingAs = ref(false);
        const stopSync = watch(
            isSaving,
            (saving) => {
                harness.isAnySaving.value = saving;
            },
            { flush: 'sync' },
        );
        mountedControllers.push(stopSync);

        let dirtyAtSaveTime = 0;
        const saveWorkingCopy = vi.fn(async () => ({
            success: true,
            outPath: workingPath,
            saveMode: 'rewrite' as const,
            didSaveAs: false,
        }));
        const runSaveTransaction = vi.fn(async () => {
            dirtyAtSaveTime = harness.annotations.dirtyEntityCount();
            const handle = harness.annotations.application.value.beginSave();
            return cast<IPdfViewerSaveTransactionResult>({
                source: 'native-mutation-projection',
                nativeMutationProjection: {
                    phase: 'persist-save-native-mutations',
                    mutations: {
                        placedImages: harness.annotations.application.value.store.dirtyEntities(),
                    },
                },
                commitAnnotationSave: () => {
                    harness.annotations.application.value.acknowledgeSave(handle);
                },
            });
        });
        const trySavePdfNativeMutations = vi.fn(async () => ({
            success: true,
            outPath: workingPath,
            saveMode: 'rewrite' as const,
            didSaveAs: false,
        }));
        const hasPendingUnsavedChanges = computed(() =>
            hasAnnotationChanges({
                pdfViewerRef: ref(null),
                documentAnnotations: harness.annotations,
            }),
        );
        const saveService = useWorkspaceSaveService({
            status: {
                isSaving,
                isSavingAs,
            },
            document: {
                sessionKey: ref('session-1'),
                workingCopyPath: ref(workingPath),
                originalPath: ref(requireDocumentRef('browser://documents/source.pdf')),
                revisionToken: ref(revision),
            },
            hasPendingUnsavedChanges,
            annotations: {
                dirty: ref(false),
                markSaved: vi.fn(),
                getDirtyEntityCount: harness.annotations.dirtyEntityCount,
                hasChanges: () =>
                    hasAnnotationChanges({
                        pdfViewerRef: ref(null),
                        documentAnnotations: harness.annotations,
                    }),
                openNoteCount: ref(0),
                persistOpenNotes: async () => true,
            },
            metadata: {
                totalPages: ref(1),
                pageLabelsDirty: ref(false),
                pageLabelRanges: ref([]),
                bookmarksDirty: ref(false),
                bookmarkItems: ref([]),
                untitledBookmarkLabel: 'Untitled',
                markPageLabelsSaved: vi.fn(),
                markBookmarksSaved: vi.fn(),
            },
            pdf: {
                document: shallowRef<IPdfDocument | null>(loadedDocument),
                viewer: ref(null),
                commitEditorsForSave: harness.annotations.commitPendingDraftsForSave,
                runSaveTransaction,
                getSourceData: async () => new Uint8Array([37, 80, 68, 70]),
            },
            persistence: {
                validatePdfPath: async () => ({
                    isValid: true,
                    tool: 'native',
                    errors: [],
                    warnings: [],
                }),
                saveWorkingCopy,
                saveAs: vi.fn(),
                trySavePdfNativeMutations,
            },
            shapes: {
                hasChanges: harness.annotations.hasCanonicalShapeChanges,
                hasManagedShapes: harness.annotations.hasManagedShapes,
            },
            lifecycle: {
                loadRecentFiles: vi.fn(),
                commitDrafts: async () => {},
            },
            runWithDocumentOperationLease: createWorkspaceDocumentController({ tabId: 'tab-1' }).operationLease.runExclusive,
        });

        expect(saveService.canSave.value).toBe(false);

        harness.controller.pendingImagePlacement.value = pendingStampDraft();
        expect(harness.annotations.hasCanonicalChanges()).toBe(true);
        expect(hasPendingUnsavedChanges.value).toBe(true);
        expect(saveService.canSave.value).toBe(true);

        await expect(saveService.handleSave()).resolves.toBe(true);
        expect(harness.controller.pendingImagePlacement.value).toBeNull();
        expect(dirtyAtSaveTime).toBe(1);
        expect(harness.annotations.application.value.store.list()).toEqual([
            expect.objectContaining({
                kind: 'placed-image',
                image: expect.objectContaining({ dataBase64: 'AQID' }),
            }),
        ]);
        expect(trySavePdfNativeMutations).toHaveBeenCalledOnce();
        expect(saveService.canSave.value).toBe(false);

        // If finalization cannot commit a pending picture, Save refuses rather than silently dropping it.
        harness.slot.session.value!.pageMetrics.value = [];
        harness.controller.pendingImagePlacement.value = pendingStampDraft();
        expect(saveService.canSave.value).toBe(true);
        await expect(saveService.handleSave()).resolves.toBe(false);
        expect(harness.controller.pendingImagePlacement.value).not.toBeNull();
        expect(saveWorkingCopy).not.toHaveBeenCalled();
        expect(trySavePdfNativeMutations).toHaveBeenCalledOnce();
    });
});

describe('public annotation requests and document replacement', () => {
    it('creates no shape when the document is replaced while its page renders', async () => {
        const { usePdfViewerPublicApiController } = await import('@app/modules/pdf-viewer/runtime/usePdfViewerPublicApiController');
        const releaseRender = Promise.withResolvers<undefined>();
        const renderStarted = Promise.withResolvers<undefined>();
        const viewer = document.createElement('div');
        viewer.innerHTML = '<div class="page_container" data-page="1"></div>';
        const original = {
            shapes: [] as object[],
            listCommentSummaries: () => [],
        };
        const replacement = {
            shapes: [] as object[],
            listCommentSummaries: () => [],
        };
        const application = shallowRef(original);
        let revision = 1;
        const api = usePdfViewerPublicApiController(
            cast({
                viewerContainer: ref(viewer),
                cancelPendingSearchScroll: vi.fn(),
                documentSession: {
                    numPages: ref(2),
                    pdfDocument: shallowRef({}),
                    captureFence: () => revision,
                    isCurrent: (fence: number) => fence === revision,
                    ensurePageMetricsInRange: async () => undefined,
                    pageMetrics: ref([]),
                    pageMetricsVersion: ref(0),
                },
                viewportSession: {
                    currentPage: ref(1),
                    scale: { effectiveScale: ref(1) },
                    singlePageScroll: { scrollToPage: vi.fn() },
                },
                annotationSession: {
                    annotationSettings: ref(null),
                    commentCrud: { focusAnnotationComment: vi.fn() },
                    shapeTool: { createShape: (shape: object) => application.value.shapes.push(shape) },
                    annotationApplication: application,
                    appAnnotationHistory: {},
                    annotationEditorSurface: {},
                    highlightComposable: {},
                },
                waitForViewerLoadSettled: async () => undefined,
                renderVisiblePages: async () => {
                    renderStarted.resolve(undefined);
                    await releaseRender.promise;
                },
            }),
        );

        const creation = api.createShapeAnnotation(
            cast({
                pageNumber: 1,
                tool: 'rectangle',
                rect: {
                    left: 0.1,
                    top: 0.1,
                    width: 0.2,
                    height: 0.2,
                },
            }),
        );
        await renderStarted.promise;
        // A page deletion reloads the document, with its own annotation store.
        revision += 1;
        application.value = replacement;
        releaseRender.resolve(undefined);

        await expect(creation).resolves.toMatchObject({ created: false });
        expect(original.shapes).toHaveLength(0);
        expect(replacement.shapes).toHaveLength(0);
        viewer.remove();
    });
});

it('cancels a crop gesture when the view rotates and accepts a fresh rotated gesture', async () => {
    const viewer = document.createElement('div');
    viewer.innerHTML = '<div class="page_container" data-page="1"></div>';
    const page = viewer.firstElementChild as HTMLElement;
    const viewRotation = ref<0 | 90>(0);
    vi.spyOn(viewer, 'getBoundingClientRect').mockImplementation(() => new DOMRect(0, 0, 600, 800));
    vi.spyOn(page, 'getBoundingClientRect').mockImplementation(() =>
        viewRotation.value === 0 ? new DOMRect(0, 0, 600, 800) : new DOMRect(0, 0, 800, 600),
    );
    let crop!: ReturnType<typeof usePdfCropSelection>;
    const app = createApp(
        defineComponent({
            setup() {
                crop = usePdfCropSelection({
                    viewerContainer: ref(viewer),
                    viewRotation,
                });
                return () => h('div');
            },
        }),
    );
    app.mount(document.createElement('div'));
    const pointer = (width: number, height: number) => ({
        clientX: 60,
        clientY: 80,
        overlayRect: {
            left: 0,
            top: 0,
            width,
            height,
        },
    });
    try {
        const oldSelection = crop.startCropSelection();
        crop.onPointerStart(pointer(600, 800));
        viewRotation.value = 90;
        await nextTick();
        crop.onPointerEnd(pointer(800, 600));
        await expect(oldSelection).resolves.toBeNull();
        const newSelection = crop.startCropSelection();
        crop.onPointerStart(pointer(800, 600));
        crop.onPointerEnd({
            ...pointer(800, 600),
            clientX: 300,
            clientY: 400,
        });
        await expect(newSelection).resolves.toMatchObject({
            viewRotation: 90,
            pageRect: {
                width: 800,
                height: 600,
            },
        });
    } finally {
        app.unmount();
    }
});
