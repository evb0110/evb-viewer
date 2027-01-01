// @vitest-environment happy-dom

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { ensurePdfPageIdentityScope, formatPdfAnnotationDomId } from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import type { IRenderPdfAnnotationLayerOptions } from '@app/modules/pdf-viewer/runtime/rendering/createPdfAnnotationLayer';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';

const structTreeLayerFactory = vi.fn();
const annotationLayerRender = vi.fn();

// Exercise the real layer. A host may have already supplied an accessible
// name before the viewer enhances a link.
vi.mock('@app/modules/pdf-viewer/runtime/rendering/createPdfAnnotationLayer', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@app/modules/pdf-viewer/runtime/rendering/createPdfAnnotationLayer')>();
    return {
        ...actual,
        async renderPdfAnnotationLayer(options: IRenderPdfAnnotationLayerOptions) {
            annotationLayerRender(options);
            const layer = await actual.renderPdfAnnotationLayer(options);
            layer.div.querySelector('[data-element-id="existing-aria-label-link"]')?.setAttribute('aria-label', 'Existing accessible name');
            layer.div.querySelector('[data-element-id="existing-labelledby-link"]')?.setAttribute('aria-labelledby', 'external-heading-id');
            return layer;
        },
    };
});

vi.mock('@app/modules/pdf-viewer/runtime/rendering/createPdfStructTreeLayer', () => ({
    createPdfStructTreeLayer: (...args: unknown[]) => structTreeLayerFactory(...args),
}));

const platformApi = createPlatformApiFixture();
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));

vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, unknown>) => {
            if (key === 'annotations.externalLink') {
                return `Link to ${String(params?.url ?? '')}`;
            }
            if (key === 'annotations.internalLink') {
                return 'Link to another place in this document';
            }
            return key;
        },
    }),
}));

const { usePdfAnnotationLayerRenderer, isEligibleForStructTreeLinkOwnership } =
    await import('@app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer');
const { usePdfTextLayerRenderer } = await import('@app/modules/pdf-viewer/runtime/composables/pdf/usePdfTextLayerRenderer');

function createRenderer(overrides: Record<string, unknown> = {}) {
    const navigateToDestination = vi.fn();
    return {
        navigateToDestination,
        ...usePdfAnnotationLayerRenderer({
            numPages: ref(3),
            currentPage: ref(1),
            pdfDocument: ref({ annotationStorage: {} } as never),
            navigateToDestination,
            ...overrides,
        }),
    };
}

function createPageProxy(annotations: object[] = []) {
    return {
        pageNumber: 1,
        getAnnotations: vi.fn(async () => annotations.map((annotation) => ({ rect: [10, 20, 135, 60], ...annotation }))),
        rotate: 0,
        view: [0, 0, 200, 300],
    };
}

describe('usePdfAnnotationLayerRenderer', () => {
    beforeEach(() => {
        annotationLayerRender.mockClear();
        structTreeLayerFactory.mockReset();
        vi.mocked(platformApi.shell.openExternal).mockReset().mockResolvedValue(undefined);
    });

    it('keeps foreign links visible while the canonical ownership parse is pending', async () => {
        const annotationProjectionReady = ref(false);
        const renderer = createRenderer({ annotationProjectionReady });
        const pdfPage = createPageProxy([
            {
                id: 'link-1',
                annotationType: 2,
                noHTML: false,
            },
            {
                id: 'owned-1',
                annotationType: 10,
                noHTML: false,
            },
        ]);
        const annotationLayerDiv = document.createElement('div');

        await renderer.renderAnnotationLayer(
            pdfPage as never,
            annotationLayerDiv,
            {
                width: 200,
                height: 300,
                rotation: 0,
            } as never,
            1,
        );

        expect(annotationLayerRender).toHaveBeenLastCalledWith(
            expect.objectContaining({ annotations: [expect.objectContaining({ id: 'link-1' })] }),
        );

        annotationProjectionReady.value = true;
        await renderer.renderAnnotationLayer(
            pdfPage as never,
            annotationLayerDiv,
            {
                width: 200,
                height: 300,
                rotation: 0,
            } as never,
            1,
        );

        expect(annotationLayerRender).toHaveBeenLastCalledWith(
            expect.objectContaining({
                annotations: expect.arrayContaining([
                    expect.objectContaining({ id: 'link-1' }),
                    expect.objectContaining({ id: 'owned-1' }),
                ]),
            }),
        );
    });

    it('names native link anchors cleanly, routes destinations, opens external URIs once, and suppresses dragged clicks', async () => {
        const renderer = createRenderer();
        const annotationLayerDiv = document.createElement('div');
        document.body.append(annotationLayerDiv);
        try {
            const pdfPage = createPageProxy([
                {
                    id: 'contents-link',
                    annotationType: 2,
                    dest: ['page-7'],
                    contentsObj: { str: '  Go to page 7  ' },
                    overlaidText: 'Ignored caption',
                },
                {
                    id: 'caption-fallback-link',
                    annotationType: 2,
                    dest: 'chapter-two',
                    contentsObj: { str: '   ' },
                    overlaidText: 'Go to page 2',
                },
                {
                    id: 'blank-internal-link',
                    annotationType: 2,
                    dest: ['page-3'],
                },
                {
                    id: 'external-overlaid-link',
                    annotationType: 2,
                    url: 'https://example.com/overlaid',
                    overlaidText: 'Open Example Docs',
                },
                {
                    id: 'external-clipped-link',
                    annotationType: 2,
                    url: 'https://example.com/evb-interop-corpus',
                    overlaidText: 'es.',
                    overlaidTextClipped: true,
                },
                {
                    id: 'external-fallback-link',
                    annotationType: 2,
                    url: 'https://example.com/fallback',
                },
                {
                    id: 'disallowed-protocol-link',
                    annotationType: 2,
                    url: 'javascript:alert(1)',
                },
                {
                    id: 'existing-aria-label-link',
                    annotationType: 2,
                    dest: ['page-4'],
                    contentsObj: { str: 'Should not overwrite' },
                },
                {
                    id: 'existing-labelledby-link',
                    annotationType: 2,
                    dest: ['page-5'],
                    contentsObj: { str: 'Should not overwrite' },
                },
                {
                    id: 'named-action-link',
                    annotationType: 2,
                    action: 'NextPage',
                    contentsObj: { str: 'Ignored for unsupported action' },
                },
                {
                    id: 'blocked-ftp',
                    annotationType: 2,
                    blockedUrlLabel: 'ftp://example.com/blocked',
                },
                {
                    id: 'oc-gated-link',
                    annotationType: 2,
                    dest: ['page-6'],
                    oc: 'ocg-1',
                },
            ]);

            await renderer.renderAnnotationLayer(
                pdfPage as never,
                annotationLayerDiv,
                {
                    width: 200,
                    height: 300,
                    rotation: 0,
                } as never,
                1,
            );

            const byId = (id: string) => annotationLayerDiv.querySelector<HTMLAnchorElement>(`a[data-element-id="${id}"]`)!;

            expect(byId('contents-link').getAttribute('aria-label')).toBe('Go to page 7');
            expect(byId('contents-link').title).toBe('Ignored caption');
            expect(byId('contents-link').id).toBe(
                formatPdfAnnotationDomId(ensurePdfPageIdentityScope(annotationLayerDiv), 'contents-link'),
            );
            expect(byId('caption-fallback-link').getAttribute('aria-label')).toBe('Go to page 2');
            expect(byId('blank-internal-link').getAttribute('aria-label')).toBe('Link to another place in this document');
            expect(byId('external-overlaid-link').getAttribute('aria-label')).toBe('Open Example Docs');
            expect(byId('external-clipped-link').getAttribute('aria-label')).toBe('Link to https://example.com/evb-interop-corpus');
            expect(byId('external-clipped-link').hasAttribute('title')).toBe(false);
            expect(byId('external-fallback-link').getAttribute('aria-label')).toBe('Link to https://example.com/fallback');
            expect(byId('existing-aria-label-link').getAttribute('aria-label')).toBe('Existing accessible name');
            expect(byId('existing-labelledby-link').getAttribute('aria-label')).toBeNull();
            expect(byId('existing-labelledby-link').getAttribute('aria-labelledby')).toBe('external-heading-id');
            expect(byId('named-action-link').getAttribute('aria-label')).toBeNull();
            expect(isEligibleForStructTreeLinkOwnership(byId('contents-link'))).toBe(true);
            expect(isEligibleForStructTreeLinkOwnership(byId('oc-gated-link'))).toBe(false);

            // Internal click and Space activate once without fragment navigation.
            const contentsLink = byId('contents-link');
            const clickEvent = new MouseEvent('click', { bubbles: true, cancelable: true });
            contentsLink.dispatchEvent(clickEvent);
            expect(clickEvent.defaultPrevented).toBe(true);
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(1);
            expect(renderer.navigateToDestination).toHaveBeenLastCalledWith(['page-7']);

            const spaceEvent = new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true });
            contentsLink.dispatchEvent(spaceEvent);
            expect(spaceEvent.defaultPrevented).toBe(true);
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(2);

            // Drag > 5 CSS px suppresses activation; subsequent keyboard activation still works.
            contentsLink.dispatchEvent(new PointerEvent('pointerdown', { clientX: 10, clientY: 10, bubbles: true }));
            contentsLink.dispatchEvent(new MouseEvent('click', { clientX: 25, clientY: 10, bubbles: true, cancelable: true }));
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(2);

            contentsLink.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(3);

            // Orphaned pointerdown (drag off anchor) cleared by Enter keydown so AT/keyboard click works.
            contentsLink.dispatchEvent(new PointerEvent('pointerdown', { clientX: 10, clientY: 10, bubbles: true }));
            contentsLink.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
            contentsLink.dispatchEvent(new MouseEvent('click', { clientX: 0, clientY: 0, bubbles: true, cancelable: true }));
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(4);

            // Auxclick, contextmenu, and dragstart are suppressed.
            const auxEvent = new MouseEvent('auxclick', { button: 1, bubbles: true, cancelable: true });
            contentsLink.dispatchEvent(auxEvent);
            expect(auxEvent.defaultPrevented).toBe(true);
            const contextEvent = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
            contentsLink.dispatchEvent(contextEvent);
            expect(contextEvent.defaultPrevented).toBe(true);
            const dragEvent = new Event('dragstart', { bubbles: true, cancelable: true });
            contentsLink.dispatchEvent(dragEvent);
            expect(dragEvent.defaultPrevented).toBe(true);

            // External links keep href-free role="link" semantics and open once per gesture.
            const externalLink = byId('external-fallback-link');
            expect(externalLink.hasAttribute('href')).toBe(false);
            expect(externalLink.hasAttribute('target')).toBe(false);
            expect(externalLink.hasAttribute('rel')).toBe(false);
            expect(externalLink.getAttribute('role')).toBe('link');
            expect(externalLink.getAttribute('tabindex')).toBe('0');
            expect(externalLink.dataset.href).toBe('https://example.com/fallback');

            externalLink.dispatchEvent(new PointerEvent('pointerdown', { clientX: 5, clientY: 5, bubbles: true }));
            externalLink.dispatchEvent(new MouseEvent('click', { clientX: 20, clientY: 5, bubbles: true, cancelable: true }));
            expect(platformApi.shell.openExternal).not.toHaveBeenCalled();

            externalLink.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
            expect(platformApi.shell.openExternal).toHaveBeenCalledTimes(1);
            expect(platformApi.shell.openExternal).toHaveBeenLastCalledWith('https://example.com/fallback');

            externalLink.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
            expect(platformApi.shell.openExternal).toHaveBeenCalledTimes(2);

            externalLink.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
            expect(platformApi.shell.openExternal).toHaveBeenCalledTimes(3);

            // An inert legacy link is discoverable, but never exposes a target to the browser or shell.
            const blocked = byId('blocked-ftp');
            expect(blocked.getAttribute('aria-label')).toBe('Link to ftp://example.com/blocked');
            expect(blocked.hasAttribute('href')).toBe(false);
            expect(blocked.dataset.href).toBeUndefined();
            blocked.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
            blocked.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
            // Disallowed protocols never invoke shell openExternal.
            byId('disallowed-protocol-link').dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
            expect(platformApi.shell.openExternal).toHaveBeenCalledTimes(3);
        } finally {
            annotationLayerDiv.remove();
        }
    });

    it('scopes quad link SVG clipPath IDs per rendered annotation layer without colliding across split panes', async () => {
        const paneA = document.createElement('div');
        const paneB = document.createElement('div');
        document.body.append(paneA, paneB);
        try {
            const rendererA = createRenderer();
            const rendererB = createRenderer();
            const viewport = {
                width: 200,
                height: 300,
                rotation: 0,
            };

            await rendererA.renderAnnotationLayer(
                createPageProxy([
                    {
                        id: '12R',
                        annotationType: 2,
                        dest: ['page-2'],
                        contentsObj: { str: 'Pane A quad link' },
                        quadPoints: [10, 60, 65, 60, 10, 50, 65, 50, 20, 40, 130, 40, 20, 20, 130, 20],
                    },
                ]) as never,
                paneA,
                viewport as never,
                1,
            );
            await rendererB.renderAnnotationLayer(
                createPageProxy([
                    {
                        id: '12R',
                        annotationType: 2,
                        dest: ['page-5'],
                        contentsObj: { str: 'Pane B quad link' },
                        quadPoints: [10, 60, 110, 60, 10, 45, 110, 45, 10, 40, 135, 40, 10, 20, 135, 20],
                    },
                ]) as never,
                paneB,
                viewport as never,
                1,
            );

            const sectionA = paneA.querySelector<HTMLElement>('section.linkAnnotation')!;
            const sectionB = paneB.querySelector<HTMLElement>('section.linkAnnotation')!;
            const clipPathA = paneA.querySelector<SVGClipPathElement>('clipPath[id], clippath[id]')!;
            const clipPathB = paneB.querySelector<SVGClipPathElement>('clipPath[id], clippath[id]')!;
            const anchorA = paneA.querySelector<HTMLAnchorElement>('a[data-element-id="12R"]')!;
            const anchorB = paneB.querySelector<HTMLAnchorElement>('a[data-element-id="12R"]')!;

            expect(sectionA.dataset.annotationId).toBe('12R');
            expect(sectionB.dataset.annotationId).toBe('12R');
            expect(clipPathA.id).toBeTruthy();
            expect(clipPathB.id).toBeTruthy();
            expect(clipPathA.id).not.toBe(clipPathB.id);
            expect(sectionA.style.clipPath).toContain(`#${clipPathA.id}`);
            expect(sectionB.style.clipPath).toContain(`#${clipPathB.id}`);

            expect(anchorA.getAttribute('aria-label')).toBe('Pane A quad link');
            expect(anchorB.getAttribute('aria-label')).toBe('Pane B quad link');
            anchorA.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
            anchorB.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
            expect(rendererA.navigateToDestination).toHaveBeenCalledWith(['page-2']);
            expect(rendererB.navigateToDestination).toHaveBeenCalledWith(['page-5']);
        } finally {
            paneA.remove();
            paneB.remove();
        }
    });

    it('transfers tagged PDF Link ARIA ownership onto the working native anchor in both arrival orders', async () => {
        const createTaggedLinkStructLayer = (altText: string) => {
            const structTreeDom = document.createElement('span');
            structTreeDom.className = 'structTree';
            const linkSpan = document.createElement('span');
            linkSpan.setAttribute('role', 'link');
            const textChild = document.createElement('span');
            textChild.id = 'p1_link_0';
            linkSpan.append(textChild);
            structTreeDom.append(linkSpan);

            const deferred = Promise.withResolvers<HTMLElement>();
            const getAriaAttributes = vi.fn(async (annotationId: string, options?: { enableLinkOwnership?: boolean }) => {
                if (annotationId !== 'tagged-1') {
                    return null;
                }
                if (options?.enableLinkOwnership) {
                    linkSpan.removeAttribute('role');
                }
                return new Map<string, string>([
                    ['aria-label', altText],
                    ['aria-owns', textChild.id],
                ]);
            });
            return {
                deferred,
                linkSpan,
                structTreeLayer: {
                    render: vi.fn(() => deferred.promise),
                    updateTextLayer: vi.fn(),
                    getAriaAttributes,
                },
            };
        };

        // Arrival order 1: annotation layer renders and works first; deferred struct tree hydrates later.
        const deferredMock = createTaggedLinkStructLayer('Tagged chapter seven');
        structTreeLayerFactory.mockReturnValueOnce(deferredMock.structTreeLayer);
        let motionActive = true;
        let settleScroll!: () => void;
        const scrollActivity = {
            isMotionActive: () => motionActive,
            waitUntilSettled: () =>
                new Promise<void>((resolve) => {
                    settleScroll = resolve;
                }),
            flushSettled: vi.fn(),
        };

        const pageContainer = document.createElement('div');
        pageContainer.className = 'page_container';
        pageContainer.dataset.page = '1';
        const renderLayer = document.createElement('div');
        renderLayer.className = 'page_canvas__render-layer';
        const textLayerDiv = document.createElement('div');
        textLayerDiv.className = 'text-layer';
        const annotationLayerDiv = document.createElement('div');
        annotationLayerDiv.className = 'annotation-layer';
        pageContainer.append(renderLayer, textLayerDiv, annotationLayerDiv);
        document.body.append(pageContainer);

        try {
            const pdfPage = {
                ...createPageProxy([
                    {
                        id: 'tagged-1',
                        annotationType: 2,
                        dest: ['page-7'],
                    },
                ]),
                getTextContent: vi.fn(async () => ({ items: [], styles: {} })),
                getStructTree: vi.fn(async () => ({ role: 'Document' })),
            };
            const viewport = {
                width: 200,
                height: 300,
                rotation: 0,
                rawDims: { pageWidth: 200, pageHeight: 300 },
            };

            const annotationRenderer = createRenderer();
            const textRenderer = usePdfTextLayerRenderer({
                searchPageMatches: new Map(),
                currentSearchMatch: null,
                workingCopyPath: null,
                documentRevisionToken: null,
                scrollActivity: scrollActivity as never,
            });

            await textRenderer.renderTextLayer(pdfPage as never, textLayerDiv, viewport as never, undefined, { eagerTextLayer: true });
            await annotationRenderer.renderAnnotationLayer(pdfPage as never, annotationLayerDiv, viewport as never, 1);

            const anchor = annotationLayerDiv.querySelector<HTMLAnchorElement>('a[data-element-id="tagged-1"]')!;
            // Before deferred struct tree completes, fallback label is present and link works immediately.
            expect(anchor.getAttribute('aria-label')).toBe('Link to another place in this document');
            anchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
            expect(annotationRenderer.navigateToDestination).toHaveBeenCalledTimes(1);

            // Now scroll settles and deferred struct tree finishes.
            motionActive = false;
            deferredMock.deferred.resolve(deferredMock.linkSpan.parentElement!);
            settleScroll();
            await vi.waitFor(() => {
                expect(anchor.getAttribute('aria-label')).toBe('Tagged chapter seven');
            });
            expect(anchor.getAttribute('aria-owns')).toBe('p1_link_0');
            expect(deferredMock.linkSpan.hasAttribute('role')).toBe(false);
            expect(deferredMock.structTreeLayer.getAriaAttributes).toHaveBeenCalledWith('tagged-1', {
                enableLinkOwnership: true,
            });

            // Arrival order 2: struct tree already exists, then annotation layer re-renders and syncs.
            await annotationRenderer.renderAnnotationLayer(pdfPage as never, annotationLayerDiv, viewport as never, 1);
            const rerenderedAnchor = annotationLayerDiv.querySelector<HTMLAnchorElement>('a[data-element-id="tagged-1"]')!;
            expect(rerenderedAnchor).not.toBe(anchor);
            textRenderer.syncStructTreeAnnotationLinks(textLayerDiv, annotationLayerDiv);
            await vi.waitFor(() => {
                expect(rerenderedAnchor.getAttribute('aria-label')).toBe('Tagged chapter seven');
            });
            rerenderedAnchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
            expect(annotationRenderer.navigateToDestination).toHaveBeenCalledTimes(2);
        } finally {
            pageContainer.remove();
        }
    });

    it('leaves the existing layer untouched when a render is aborted', async () => {
        const pending = Promise.withResolvers<unknown[]>();
        const renderer = createRenderer();
        const abortController = new AbortController();
        const pdfPage = { getAnnotations: vi.fn(() => pending.promise) };
        const annotationLayerDiv = document.createElement('div');
        annotationLayerDiv.innerHTML = '<section class="existingAnnotation"></section>';

        const renderPromise = renderer.renderAnnotationLayer(
            pdfPage as never,
            annotationLayerDiv,
            {
                width: 200,
                height: 300,
                rotation: 0,
            } as never,
            1,
            { signal: abortController.signal },
        );
        await Promise.resolve();
        abortController.abort();
        pending.resolve([]);

        await expect(renderPromise).resolves.toBeNull();
        expect(annotationLayerRender).not.toHaveBeenCalled();
        expect(annotationLayerDiv.innerHTML).toContain('existingAnnotation');
    });

    it('ignores empty destination arrays instead of labeling them as internal links', async () => {
        const renderer = createRenderer();
        const pdfPage = createPageProxy([
            {
                id: 'empty-dest-link',
                annotationType: 2,
                dest: [],
            },
        ]);
        const annotationLayerDiv = document.createElement('div');

        await renderer.renderAnnotationLayer(
            pdfPage as never,
            annotationLayerDiv,
            {
                width: 200,
                height: 300,
                rotation: 0,
            } as never,
            1,
        );

        const anchor = annotationLayerDiv.querySelector<HTMLAnchorElement>('a[data-element-id="empty-dest-link"]');
        expect(anchor?.getAttribute('aria-label')).toBeNull();
    });
});
