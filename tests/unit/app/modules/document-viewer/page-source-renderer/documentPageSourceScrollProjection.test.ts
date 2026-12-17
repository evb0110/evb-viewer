// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/modules/document-viewer/source/createDjvuPageSource';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, createApp, defineComponent, h, nextTick, provide, ref, shallowRef, type ComponentInternalInstance } from 'vue';
import type { TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import DocumentPageSourceFeaturePack from '@app/modules/document-viewer/page-source-renderer/DocumentPageSourceFeaturePack.vue';
import { useDocumentOpenVisualSettle } from '@app/modules/workspace-shell/composables/useDocumentOpenVisualSettle';
import { createDocumentOpenSurfaceSession } from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import {
    createDocumentViewerRuntime,
    documentViewerRuntimeKey,
    type IDocumentPageRenderRequest,
    type IDocumentPageSource,
} from '@app/modules/document-viewer/public';

const mocks = vi.hoisted(() => ({
    createDjvuPagePreviewSourceFromPath: vi.fn(),
    createDjvuPageSource: vi.fn(),
}));

vi.mock('@app/platform/browser-api/public', () => ({ createDjvuPagePreviewSourceFromPath: mocks.createDjvuPagePreviewSourceFromPath }));
vi.mock('@app/modules/document-viewer/source/createDjvuPageSource', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    createDjvuPageSource: mocks.createDjvuPageSource,
}));

const PAGE_COUNT = 400;
const unmounts: Array<() => void> = [];

afterEach(() => {
    for (const unmount of unmounts.splice(0)) {
        unmount();
    }
    vi.restoreAllMocks();
});

function layOut(widthPx: number) {
    vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(widthPx);
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(700);
    vi.spyOn(HTMLImageElement.prototype, 'complete', 'get').mockReturnValue(true);
    vi.spyOn(HTMLImageElement.prototype, 'naturalWidth', 'get').mockReturnValue(600);
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 860, 1_146));
}

async function openLongDjvu() {
    layOut(900);
    const documentRef = '/documents/long.djvu' as TDocumentRef;
    const renderRequests: IDocumentPageRenderRequest[] = [];
    const source: IDocumentPageSource = {
        kind: 'djvu',
        documentRef,
        pageCount: PAGE_COUNT,
        getPageMetrics: vi.fn(async () => ({ widthPoints: 600, heightPoints: 800, rotation: 0 as const })),
        renderPage: vi.fn(async (request: IDocumentPageRenderRequest) => {
            renderRequests.push(request);
            return {
                bytes: 480_000,
                heightPx: 800,
                release: vi.fn(),
                surface: 'data:image/png;base64,',
                widthPx: request.widthPx,
            };
        }),
        dispose: vi.fn(),
    };
    mocks.createDjvuPagePreviewSourceFromPath.mockImplementation(async (path: TDocumentRef) => ({ path }));
    mocks.createDjvuPageSource.mockResolvedValue(source);
    const surface = createDocumentOpenSurfaceSession();
    surface.begin({ documentId: documentRef, documentRevision: 'open-intent:long', provisional: true }, null, 1);
    let authority!: ReturnType<typeof createDocumentViewerRuntime>;
    let settled!: Readonly<{ value: boolean }>;
    const renders = new Map<string, number>();
    const app = createApp(
        defineComponent({
            setup() {
                authority = createDocumentViewerRuntime(ref('djvu'), surface);
                const featurePack = shallowRef<{ isDocumentLoading?: () => boolean } | null>(null);
                settled = useDocumentOpenVisualSettle({
                    isLoading: computed(() => featurePack.value?.isDocumentLoading?.() ?? false),
                    pdfError: ref(null),
                    djvuError: ref(null),
                    showDjvuSource: ref(true),
                    openSurface: surface,
                }).documentOpenSettled;
                provide(documentViewerRuntimeKey, authority);
                return () =>
                    h(
                        'div',
                        { ref: (element: unknown) => authority.bindViewportElement(element instanceof HTMLElement ? element : null) },
                        [
                            h('section', {
                                ref: (element: unknown) =>
                                    authority.bindOpeningPageElement(element instanceof HTMLElement ? element : null),
                                'data-document-page-number': String(surface.viewportSession.value.requestedPage),
                                'data-open-surface-frame-owner': surface.snapshot.value.openingPageFrame?.ownerId ?? '',
                                'data-open-surface-generation': String(surface.snapshot.value.generation),
                                'data-page-number': String(surface.viewportSession.value.requestedPage),
                            }),
                            h(DocumentPageSourceFeaturePack, {
                                documentRevisionToken: requireDocumentRevisionToken(`revision:${documentRef}`),
                                isActive: true,
                                isResizing: false,
                                ref: featurePack,
                                src: documentRef,
                            }),
                        ],
                    );
            },
        }),
    );
    app.component('AppButton', defineComponent({ props: ['label'], setup: (props) => () => h('button', props.label) }));
    app.mixin({
        updated(this: { $: ComponentInternalInstance }) {
            const name = this.$.type.__name ?? 'anonymous';
            renders.set(name, (renders.get(name) ?? 0) + 1);
        },
    });
    const root = document.createElement('div');
    document.body.append(root);
    app.mount(root);
    unmounts.push(() => {
        app.unmount();
        root.remove();
    });
    await vi.waitFor(() => expect(settled.value).toBe(true));
    const viewport = authority.viewportElement.value!;
    return {
        renderRequests,
        renders,
        mountedPageNumbers: () =>
            [...root.querySelectorAll<HTMLElement>('[data-testid="document-page-source-page"]')].map((page) =>
                Number(page.dataset.pageNumber),
            ),
        async scrollTo(top: number) {
            viewport.scrollTop = top;
            authority.dispatchViewportEvent('scroll', new Event('scroll'));
            await nextTick();
        },
        async settleFrames() {
            await new Promise((resolve) => setTimeout(resolve, 50));
        },
        /** Waits until page renders that are still finishing stop re-rendering the view. */
        async quiesce() {
            await vi.waitFor(
                async () => {
                    renders.clear();
                    await new Promise((resolve) => setTimeout(resolve, 100));
                    expect(renders.size).toBe(0);
                },
                { timeout: 10_000, interval: 0 },
            );
        },
        authority,
    };
}

describe('page-source scroll projection', () => {
    it('re-renders no page binding while a scroll stays within the same pages', async () => {
        const view = await openLongDjvu();
        // The opening places its first page after it settles; scroll again until
        // the viewport shows the target pages, then measure from there.
        await vi.waitFor(async () => {
            await view.scrollTo(40_000);
            await view.settleFrames();
            expect(view.mountedPageNumbers()).toContain(35);
        });
        await view.quiesce();
        const mounted = view.mountedPageNumbers();
        const scrollEvents = 30;

        for (let step = 1; step <= scrollEvents; step += 1) {
            await view.scrollTo(40_000 + step * 3);
        }

        // The view used to re-render once per scroll event.
        expect(view.renders.get('DocumentPageSourceFeaturePack') ?? 0).toBe(0);
        expect(view.renders.get('DocumentPageSourcePageVisual') ?? 0).toBe(0);
        expect(view.mountedPageNumbers()).toEqual(mounted);

        // Scrolling on to other pages still mounts them.
        await view.scrollTo(200_000);
        await view.settleFrames();
        expect(view.mountedPageNumbers()).not.toEqual(mounted);
    });

    it('renders the same resident pages again at the width a resize gives them', async () => {
        const view = await openLongDjvu();
        await view.settleFrames();
        const firstWidth = Math.max(...view.renderRequests.map((request) => request.widthPx));
        view.renderRequests.length = 0;

        // A wider window fits wider pages; the resident pages stay the same.
        layOut(1_300);
        view.authority.dispatchViewportEvent('scroll', new Event('scroll'));
        await vi.waitFor(() => expect(view.renderRequests.some((request) => request.widthPx > firstWidth)).toBe(true));
    });
});
