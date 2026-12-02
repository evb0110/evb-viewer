// @vitest-environment happy-dom

import {beforeEach, describe, expect, it, vi} from 'vitest';
import {ref} from 'vue';
import type {IPdfjsLinkService} from '@app/types/pdfjsLinkService';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';

interface IMockRenderedAnnotation {
    id?: string;
    annotationType?: number;
    subtype?: string;
    url?: string;
    dest?: string | unknown[];
    action?: string;
    contentsObj?: {str?: string};
    overlaidText?: string;
    hidden?: boolean;
    oc?: string;
    preExistingAriaLabel?: string;
    preExistingAriaLabelledBy?: string;
    quadClipRect?: {
        x: number;
        y: number;
        width: number;
        height: number;
    };
}

const SVG_NS = 'http://www.w3.org/2000/svg';

const annotationLayerCtor = vi.fn();
const annotationLayerRender = vi.fn(
    async (options: {annotations?: IMockRenderedAnnotation[]; div?: HTMLElement; linkService?: IPdfjsLinkService}) => {
        const div = options.div;
        const linkService = options.linkService;
        if (!div || !linkService) {
            return;
        }
        div.replaceChildren();
        for (const annotation of options.annotations ?? []) {
            if (annotation.annotationType !== 2 && annotation.subtype?.toLowerCase() !== 'link') {
                continue;
            }
            const section = document.createElement('section');
            section.className = 'linkAnnotation';
            if (annotation.id) {
                section.dataset.annotationId = annotation.id;
            }
            if (annotation.hidden) {
                section.style.visibility = 'hidden';
            }
            if (annotation.quadClipRect && annotation.id) {
                const clipId = `clippath_${annotation.id}`;
                const svg = document.createElementNS(SVG_NS, 'svg');
                svg.classList.add('quadrilateralsContainer');
                const defs = document.createElementNS(SVG_NS, 'defs');
                const clipPath = document.createElementNS(SVG_NS, 'clipPath');
                clipPath.setAttribute('id', clipId);
                clipPath.setAttribute('clipPathUnits', 'objectBoundingBox');
                const rect = document.createElementNS(SVG_NS, 'rect');
                rect.setAttribute('x', String(annotation.quadClipRect.x));
                rect.setAttribute('y', String(annotation.quadClipRect.y));
                rect.setAttribute('width', String(annotation.quadClipRect.width));
                rect.setAttribute('height', String(annotation.quadClipRect.height));
                clipPath.append(rect);
                defs.append(clipPath);
                svg.append(defs);
                section.append(svg);
                section.style.clipPath = `url(#${clipId})`;
            }
            const anchor = document.createElement('a');
            if (annotation.id) {
                anchor.id = `pdfjs_internal_id_${annotation.id}`;
                anchor.setAttribute('data-element-id', annotation.id);
            }
            if (annotation.preExistingAriaLabel) {
                anchor.setAttribute('aria-label', annotation.preExistingAriaLabel);
            }
            if (annotation.preExistingAriaLabelledBy) {
                anchor.setAttribute('aria-labelledby', annotation.preExistingAriaLabelledBy);
            }
            if (annotation.url) {
                linkService.addLinkAttributes(anchor, annotation.url, false);
                section.append(anchor);
            } else if (annotation.action) {
                anchor.href = linkService.getAnchorUrl('');
                anchor.onclick = () => {
                    linkService.executeNamedAction(annotation.action!);
                    return false;
                };
                if (annotation.overlaidText) {
                    anchor.title = annotation.overlaidText;
                }
                section.append(anchor);
            } else if (annotation.dest) {
                anchor.href = linkService.getDestinationHash(annotation.dest);
                anchor.onclick = () => {
                    void linkService.goToDestination(annotation.dest!);
                    return false;
                };
                section.setAttribute('data-internal-link', '');
                if (annotation.overlaidText) {
                    anchor.title = annotation.overlaidText;
                }
                section.append(anchor);
            }
            div.append(section);
        }
    },
);
const structTreeLayerFactory = vi.fn();

vi.mock('@app/services/pdfjs/runtimeLib', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@app/services/pdfjs/runtimeLib')>();
    return {
        ...actual,
        default: {version: '6.3.317'},
        configurePdfjsWorkerSrc: vi.fn(),
        AnnotationLayer: class MockAnnotationLayer {
            constructor(options: unknown) {
                annotationLayerCtor(options);
            }

            render(options: {annotations?: IMockRenderedAnnotation[]; div?: HTMLElement; linkService?: IPdfjsLinkService}) {
                return annotationLayerRender(options);
            }
        },
        TextLayer: class MockTextLayer {
            readonly textDivs: HTMLElement[] = [];
            readonly textContentItemsStr: string[] = [];
            render() {
                return Promise.resolve();
            }
            update() {}
            cancel() {}
        },
    };
});

vi.mock('@app/services/pdfjs/pdfViewerFacade', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@app/services/pdfjs/pdfViewerFacade')>();
    return {
        ...actual,
        createPdfjsStructTreeLayer: (...args: unknown[]) => structTreeLayerFactory(...args),
    };
});

const platformApi = createElectronPlatformApiFixture();
vi.mock('@app/utils/platform', () => ({getPlatformAPI: () => platformApi}));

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

const {usePdfAnnotationLayerRenderer, isEligibleForStructTreeLinkOwnership} =
    await import('@app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer');
const {usePdfTextLayerRenderer} = await import('@app/modules/pdf-viewer/runtime/composables/pdf/usePdfTextLayerRenderer');

function createRenderer(overrides: Record<string, unknown> = {}) {
    const navigateToDestination = vi.fn();
    return {
        navigateToDestination,
        ...usePdfAnnotationLayerRenderer({
            numPages: ref(3),
            currentPage: ref(1),
            pdfDocument: ref({annotationStorage: {}} as never),
            navigateToDestination,
            ...overrides,
        }),
    };
}

function createPageProxy(annotations: unknown[] = []) {
    return {
        pageNumber: 1,
        getAnnotations: vi.fn(async () => annotations),
        rotate: 0,
        view: [0, 0, 200, 300],
    };
}

describe('usePdfAnnotationLayerRenderer', () => {
    beforeEach(() => {
        annotationLayerCtor.mockClear();
        annotationLayerRender.mockClear();
        structTreeLayerFactory.mockReset();
        vi.mocked(platformApi.shell.openExternal).mockReset().mockResolvedValue(undefined);
    });

    it('renders the static PDF.js annotation layer with the shared canvas map', async () => {
        const renderer = createRenderer();
        const viewport = {
            width: 200,
            height: 300,
            rotation: 0,
        };
        const pdfPage = createPageProxy([
            {
                id: 'stamp-1',
                annotationType: 13,
                rect: [0, 0, 10, 10],
                noHTML: false,
            },
        ]);
        const annotationLayerDiv = document.createElement('div');
        const annotationCanvasMap = new Map<string, HTMLCanvasElement>([['stamp-1', document.createElement('canvas')]]);

        await renderer.renderAnnotationLayer(pdfPage as never, annotationLayerDiv, viewport as never, 1, annotationCanvasMap);

        expect(annotationLayerCtor).toHaveBeenCalledWith(
            expect.objectContaining({
                annotationCanvasMap,
                div: annotationLayerDiv,
                page: pdfPage,
                viewport,
                annotationEditorUIManager: null,
            }),
        );
        expect(annotationLayerRender).toHaveBeenCalledWith(
            expect.objectContaining({
                annotations: expect.arrayContaining([expect.objectContaining({id: 'stamp-1'})]),
                div: annotationLayerDiv,
                page: pdfPage,
                viewport,
            }),
        );
    });

    it('filters canonical PDF refs before asking PDF.js to render them', async () => {
        const renderer = createRenderer({hiddenAnnotationIds: ref(new Set(['hidden-1']))});
        const pdfPage = createPageProxy([
            {
                id: 'hidden-1',
                annotationType: 10,
                noHTML: false,
            },
            {
                id: 'visible-1',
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

        expect(annotationLayerRender).toHaveBeenCalledWith(
            expect.objectContaining({annotations: [expect.objectContaining({id: 'visible-1'})]}),
        );
    });

    it('keeps foreign links visible while the canonical ownership parse is pending', async () => {
        const annotationProjectionReady = ref(false);
        const renderer = createRenderer({annotationProjectionReady});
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
            expect.objectContaining({annotations: [expect.objectContaining({id: 'link-1'})]}),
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
                annotations: expect.arrayContaining([expect.objectContaining({id: 'link-1'}), expect.objectContaining({id: 'owned-1'})]),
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
                    contentsObj: {str: '  Go to page 7  '},
                    overlaidText: 'Ignored caption',
                },
                {
                    id: 'caption-fallback-link',
                    annotationType: 2,
                    dest: 'chapter-two',
                    contentsObj: {str: '   '},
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
                    contentsObj: {str: 'Should not overwrite'},
                    preExistingAriaLabel: 'Existing accessible name',
                },
                {
                    id: 'existing-labelledby-link',
                    annotationType: 2,
                    dest: ['page-5'],
                    contentsObj: {str: 'Should not overwrite'},
                    preExistingAriaLabelledBy: 'external-heading-id',
                },
                {
                    id: 'named-action-link',
                    annotationType: 2,
                    action: 'NextPage',
                    contentsObj: {str: 'Ignored for unsupported action'},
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
            expect(byId('contents-link').id).toBe('pdfjs_internal_id_contents-link');
            expect(byId('caption-fallback-link').getAttribute('aria-label')).toBe('Go to page 2');
            expect(byId('blank-internal-link').getAttribute('aria-label')).toBe('Link to another place in this document');
            expect(byId('external-overlaid-link').getAttribute('aria-label')).toBe('Open Example Docs');
            expect(byId('external-fallback-link').getAttribute('aria-label')).toBe('Link to https://example.com/fallback');
            expect(byId('existing-aria-label-link').getAttribute('aria-label')).toBe('Existing accessible name');
            expect(byId('existing-labelledby-link').getAttribute('aria-label')).toBeNull();
            expect(byId('existing-labelledby-link').getAttribute('aria-labelledby')).toBe('external-heading-id');
            expect(byId('named-action-link').getAttribute('aria-label')).toBeNull();
            expect(isEligibleForStructTreeLinkOwnership(byId('contents-link'))).toBe(true);
            expect(isEligibleForStructTreeLinkOwnership(byId('oc-gated-link'))).toBe(false);

            // Internal click and Space activate once without fragment navigation.
            const contentsLink = byId('contents-link');
            const clickEvent = new MouseEvent('click', {bubbles: true, cancelable: true});
            contentsLink.dispatchEvent(clickEvent);
            expect(clickEvent.defaultPrevented).toBe(true);
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(1);
            expect(renderer.navigateToDestination).toHaveBeenLastCalledWith(['page-7']);

            const spaceEvent = new KeyboardEvent('keydown', {key: ' ', bubbles: true, cancelable: true});
            contentsLink.dispatchEvent(spaceEvent);
            expect(spaceEvent.defaultPrevented).toBe(true);
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(2);

            // Drag > 5 CSS px suppresses activation; subsequent keyboard activation still works.
            contentsLink.dispatchEvent(new PointerEvent('pointerdown', {clientX: 10, clientY: 10, bubbles: true}));
            contentsLink.dispatchEvent(new MouseEvent('click', {clientX: 25, clientY: 10, bubbles: true, cancelable: true}));
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(2);

            contentsLink.dispatchEvent(new KeyboardEvent('keydown', {key: ' ', bubbles: true, cancelable: true}));
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(3);

            // Orphaned pointerdown (drag off anchor) cleared by Enter keydown so AT/keyboard click works.
            contentsLink.dispatchEvent(new PointerEvent('pointerdown', {clientX: 10, clientY: 10, bubbles: true}));
            contentsLink.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true}));
            contentsLink.dispatchEvent(new MouseEvent('click', {clientX: 0, clientY: 0, bubbles: true, cancelable: true}));
            expect(renderer.navigateToDestination).toHaveBeenCalledTimes(4);

            // Auxclick, contextmenu, and dragstart are suppressed.
            const auxEvent = new MouseEvent('auxclick', {button: 1, bubbles: true, cancelable: true});
            contentsLink.dispatchEvent(auxEvent);
            expect(auxEvent.defaultPrevented).toBe(true);
            const contextEvent = new MouseEvent('contextmenu', {bubbles: true, cancelable: true});
            contentsLink.dispatchEvent(contextEvent);
            expect(contextEvent.defaultPrevented).toBe(true);
            const dragEvent = new Event('dragstart', {bubbles: true, cancelable: true});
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

            externalLink.dispatchEvent(new PointerEvent('pointerdown', {clientX: 5, clientY: 5, bubbles: true}));
            externalLink.dispatchEvent(new MouseEvent('click', {clientX: 20, clientY: 5, bubbles: true, cancelable: true}));
            expect(platformApi.shell.openExternal).not.toHaveBeenCalled();

            externalLink.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true}));
            expect(platformApi.shell.openExternal).toHaveBeenCalledTimes(1);
            expect(platformApi.shell.openExternal).toHaveBeenLastCalledWith('https://example.com/fallback');

            externalLink.dispatchEvent(new KeyboardEvent('keydown', {key: ' ', bubbles: true, cancelable: true}));
            expect(platformApi.shell.openExternal).toHaveBeenCalledTimes(2);

            externalLink.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
            expect(platformApi.shell.openExternal).toHaveBeenCalledTimes(3);

            // Disallowed protocols never invoke shell openExternal.
            byId('disallowed-protocol-link').dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
            expect(platformApi.shell.openExternal).toHaveBeenCalledTimes(3);
        } finally {
            annotationLayerDiv.remove();
        }
    });

    it('suppresses clicks after a drag that returns near start and selects underlying text in Select mode', async () => {
        const viewer = document.createElement('div');
        viewer.className = 'pdfViewer is-text-selection-mode';
        const pageContainer = document.createElement('div');
        pageContainer.className = 'page_container';
        const textLayer = document.createElement('div');
        textLayer.className = 'text-layer';
        const textSpan = document.createElement('span');
        textSpan.textContent = 'Read Chapter Two';
        textLayer.append(textSpan);
        const annotationLayerDiv = document.createElement('div');
        annotationLayerDiv.className = 'annotation-layer';
        pageContainer.append(textLayer, annotationLayerDiv);
        viewer.append(pageContainer);
        document.body.append(viewer);

        const textNode = textSpan.firstChild!;
        const originalCaretPositionFromPoint = Reflect.get(document, 'caretPositionFromPoint');
        Reflect.set(document, 'caretPositionFromPoint', (x: number) => ({
            offsetNode: textNode,
            offset: x <= 20 ? 0 : textNode.textContent!.length,
        }));

        try {
            const renderer = createRenderer();
            await renderer.renderAnnotationLayer(
                createPageProxy([
                    {
                        id: 'drag-link',
                        annotationType: 2,
                        dest: ['page-2'],
                        contentsObj: {str: 'Read Chapter Two'},
                    },
                ]) as never,
                annotationLayerDiv,
                {
                    width: 200,
                    height: 300,
                    rotation: 0,
                } as never,
                1,
            );

            const anchor = annotationLayerDiv.querySelector<HTMLAnchorElement>('a[data-element-id="drag-link"]')!;
            expect(anchor.draggable).toBe(false);

            // Drag > 5px across linked text selects text and does not navigate.
            anchor.dispatchEvent(new PointerEvent('pointerdown', {button: 0, clientX: 10, clientY: 10, bubbles: true}));
            window.dispatchEvent(new PointerEvent('pointermove', {clientX: 40, clientY: 10, bubbles: true}));
            expect(viewer.classList.contains('is-link-drag-selecting')).toBe(true);
            expect(document.getSelection()?.toString()).toBe('Read Chapter Two');
            window.dispatchEvent(new PointerEvent('pointerup', {clientX: 40, clientY: 10, bubbles: true}));
            expect(viewer.classList.contains('is-link-drag-selecting')).toBe(false);
            anchor.dispatchEvent(new MouseEvent('click', {clientX: 40, clientY: 10, bubbles: true, cancelable: true}));
            expect(renderer.navigateToDestination).not.toHaveBeenCalled();

            // Drag > 5px and return near start before release still suppresses click navigation.
            anchor.dispatchEvent(new PointerEvent('pointerdown', {button: 0, clientX: 10, clientY: 10, bubbles: true}));
            window.dispatchEvent(new PointerEvent('pointermove', {clientX: 30, clientY: 10, bubbles: true}));
            window.dispatchEvent(new PointerEvent('pointermove', {clientX: 11, clientY: 10, bubbles: true}));
            window.dispatchEvent(new PointerEvent('pointerup', {clientX: 11, clientY: 10, bubbles: true}));
            anchor.dispatchEvent(new MouseEvent('click', {clientX: 11, clientY: 10, bubbles: true, cancelable: true}));
            expect(renderer.navigateToDestination).not.toHaveBeenCalled();
        } finally {
            if (originalCaretPositionFromPoint === undefined) {
                Reflect.deleteProperty(document, 'caretPositionFromPoint');
            } else {
                Reflect.set(document, 'caretPositionFromPoint', originalCaretPositionFromPoint);
            }
            document.getSelection()?.removeAllRanges();
            viewer.remove();
        }
    });

    it('rewrites quad link SVG clipPath IDs per rendered annotation layer without colliding across split panes', async () => {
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
                        contentsObj: {str: 'Pane A quad link'},
                        quadClipRect: {x: 0.1, y: 0.1, width: 0.4, height: 0.2},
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
                        contentsObj: {str: 'Pane B quad link'},
                        quadClipRect: {x: 0.3, y: 0.5, width: 0.5, height: 0.3},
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
            anchorA.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
            anchorB.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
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
            const getAriaAttributes = vi.fn(async (annotationId: string, options?: {enableLinkOwnership?: boolean}) => {
                if (annotationId !== 'pdfjs_internal_id_tagged-1') {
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
        structTreeLayerFactory.mockResolvedValueOnce(deferredMock.structTreeLayer);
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
                getTextContent: vi.fn(async () => ({items: [], styles: {}})),
                getStructTree: vi.fn(async () => ({role: 'Document'})),
            };
            const viewport = {
                width: 200,
                height: 300,
                rotation: 0,
                rawDims: {pageWidth: 200, pageHeight: 300},
            };

            const annotationRenderer = createRenderer();
            const textRenderer = usePdfTextLayerRenderer({
                searchPageMatches: new Map(),
                currentSearchMatch: null,
                workingCopyPath: null,
                documentRevisionToken: null,
                scrollActivity: scrollActivity as never,
            });

            await textRenderer.renderTextLayer(pdfPage as never, textLayerDiv, viewport as never, undefined, {eagerTextLayer: true});
            await annotationRenderer.renderAnnotationLayer(pdfPage as never, annotationLayerDiv, viewport as never, 1);

            const anchor = annotationLayerDiv.querySelector<HTMLAnchorElement>('a[data-element-id="tagged-1"]')!;
            // Before deferred struct tree completes, fallback label is present and link works immediately.
            expect(anchor.getAttribute('aria-label')).toBe('Link to another place in this document');
            anchor.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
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
            expect(deferredMock.structTreeLayer.getAriaAttributes).toHaveBeenCalledWith('pdfjs_internal_id_tagged-1', {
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
            rerenderedAnchor.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}));
            expect(annotationRenderer.navigateToDestination).toHaveBeenCalledTimes(2);
        } finally {
            pageContainer.remove();
        }
    });

    it('leaves the existing layer untouched when a render is aborted', async () => {
        const pending = Promise.withResolvers<unknown[]>();
        const renderer = createRenderer();
        const abortController = new AbortController();
        const pdfPage = {getAnnotations: vi.fn(() => pending.promise)};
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
            null,
            {signal: abortController.signal},
        );
        await Promise.resolve();
        abortController.abort();
        pending.resolve([]);

        await expect(renderPromise).resolves.toBeNull();
        expect(annotationLayerRender).not.toHaveBeenCalled();
        expect(annotationLayerDiv.innerHTML).toContain('existingAnnotation');
    });

    it('caches parsed annotations per page proxy while allowing a reloaded proxy to parse once', async () => {
        const renderer = createRenderer();
        const annotationLayerDiv = document.createElement('div');
        const renderAt = (pdfPage: unknown) =>
            renderer.renderAnnotationLayer(
                pdfPage as never,
                annotationLayerDiv,
                {
                    width: 200,
                    height: 300,
                    rotation: 0,
                } as never,
                1,
            );
        const firstPage = createPageProxy([
            {
                id: 'link-1',
                annotationType: 2,
                noHTML: false,
            },
        ]);
        const reloadedPage = createPageProxy([
            {
                id: 'link-1',
                annotationType: 2,
                noHTML: false,
            },
        ]);

        await renderAt(firstPage);
        await renderAt(firstPage);
        await renderAt(reloadedPage);

        expect(firstPage.getAnnotations).toHaveBeenCalledOnce();
        expect(reloadedPage.getAnnotations).toHaveBeenCalledOnce();
        expect(annotationLayerRender).toHaveBeenCalledTimes(3);
    });
});
