// @vitest-environment happy-dom

import { afterAll, afterEach, describe, expect, it, vi } from 'vitest';
import { computed, createApp, defineComponent, effectScope, h, nextTick, ref, shallowRef } from 'vue';
import { usePdfCropSelection } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCropSelection';
import { useWorkspaceViewerShellState } from '@app/modules/workspace-shell/composables/useWorkspaceViewerShellState';
import { cast } from '@tests/helpers/cast';
import { usePdfViewerFeatureController } from '@app/modules/pdf-viewer/runtime/usePdfViewerFeatureController';
import { createPdfDocumentSessionSlot, pdfDocumentSessionSlotKey } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';
import { createDocumentViewerRuntime } from '@app/modules/document-viewer/runtime/documentViewerRuntime';
import type { TDocumentPageSourceKind } from '@app/modules/document-viewer/source/documentPageSource';
import type { IDocumentWheelInteraction } from '@app/modules/document-viewer/input/documentWheelInteraction';
import type { IPdfViewerEmit, IPdfViewerProps } from '@app/modules/pdf-viewer/runtime/contracts/pdfViewerComponent.types';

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
    const viewerProps = {
        src: null,
        zoom: owner.zoomAccess,
        ...props,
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
    app.provide(
        pdfDocumentSessionSlotKey,
        documentScope.run(() => createPdfDocumentSessionSlot({ src: computed(() => viewerProps.src) }))!,
    );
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
        chassisAuthority,
        controller: controller as TFeatureController,
        emitted,
        zoom: owner.zoomAccess,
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
