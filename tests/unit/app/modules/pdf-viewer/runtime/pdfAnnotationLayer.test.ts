// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { ensurePdfPageIdentityScope, formatPdfAnnotationDomId } from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import type { IPdfPage, IPdfViewport } from '@app/types/pdfDocument';
import type { IPdfLinkService } from '@app/types/pdfLinkService';
import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import {
    destroyPdfAnnotationLayer,
    renderPdfAnnotationLayer,
    type IRenderablePdfAnnotation,
} from '@app/modules/pdf-viewer/runtime/rendering/createPdfAnnotationLayer';

function createViewport(
    overrides: {
        viewBox?: readonly number[];
        scale?: number;
        userUnit?: number;
        rotation?: number;
        dontFlip?: boolean;
    } = {},
): IPdfViewport {
    return createPdfPageViewport({
        viewBox: overrides.viewBox ?? [0, 0, 600, 800],
        scale: overrides.scale ?? 1.5,
        userUnit: overrides.userUnit ?? 1,
        rotation: overrides.rotation ?? 0,
        dontFlip: overrides.dontFlip ?? false,
    });
}

function createMockPage(view: readonly number[] = [0, 0, 600, 800], rotate = 0): IPdfPage {
    return {
        pageNumber: 1,
        rotate,
        view,
        getViewport: (options) => createViewport({ viewBox: view, scale: options.scale, rotation: options.rotation ?? rotate }),
        getTextContent: vi.fn(async () => ({ items: [], styles: {}, lang: null })),
        streamTextContent: vi.fn(() => new ReadableStream()),
        getAnnotations: vi.fn(async () => []),
        getSourceDpi: vi.fn(async () => undefined),
        getStampImage: vi.fn(async () => null),
        render: vi.fn(() => ({ promise: Promise.resolve(), cancel: vi.fn() })),
        cleanup: vi.fn(),
    };
}

function createLinkService(overrides: Partial<IPdfLinkService> = {}): IPdfLinkService {
    return {
        pagesCount: 5,
        page: 1,
        rotation: 0,
        isInPresentationMode: false,
        externalLinkEnabled: true,
        goToDestination: vi.fn(async () => {}),
        goToPage: vi.fn(),
        goToXY: vi.fn(),
        addLinkAttributes: vi.fn((link: HTMLAnchorElement, url: string) => {
            link.removeAttribute('href');
            link.removeAttribute('target');
            link.removeAttribute('rel');
            link.setAttribute('role', 'link');
            link.setAttribute('tabindex', '0');
            link.dataset.href = url;
        }),
        getDestinationHash: vi.fn(() => '#'),
        getAnchorUrl: vi.fn(() => '#'),
        setHash: vi.fn(),
        executeNamedAction: vi.fn(),
        executeSetOCGState: vi.fn(),
        ...overrides,
    };
}

function createLayerHost(withInheritedScale = false): { host: HTMLDivElement; div: HTMLDivElement } {
    const host = document.createElement('div');
    host.className = 'page_container';
    if (withInheritedScale) {
        host.style.setProperty('--scale-factor', '1.5');
        host.style.setProperty('--user-unit', '1');
        host.style.setProperty('--total-scale-factor', '1.5');
    }
    const div = document.createElement('div');
    div.className = 'annotation-layer annotationLayer';
    host.append(div);
    document.body.append(host);
    return { host, div };
}

describe('renderPdfAnnotationLayer', () => {
    afterEach(() => {
        document.body.replaceChildren();
        vi.restoreAllMocks();
    });

    it('renders internal, external, named-action, and OCG links and routes callbacks safely', async () => {
        const { div } = createLayerHost();
        const linkService = createLinkService();
        const annotations: IRenderablePdfAnnotation[] = [
            {
                id: '10R',
                annotationType: 2,
                subtype: 'Link',
                rect: [60, 700, 180, 720],
                dest: ['chapter-2'],
                overlaidText: 'Chapter 2',
            },
            {
                id: '11R',
                annotationType: 2,
                subtype: 'Link',
                rect: [60, 650, 240, 670],
                url: 'https://example.com/docs',
                newWindow: true,
                overlaidText: 'External Docs',
            },
            {
                id: '12R',
                annotationType: 2,
                subtype: 'Link',
                rect: [60, 600, 180, 620],
                url: 'mailto:reader@example.com',
            },
            {
                id: '13R',
                annotationType: 2,
                subtype: 'Link',
                rect: [60, 550, 180, 570],
                action: 'NextPage',
            },
            {
                id: '14R',
                annotationType: 2,
                subtype: 'Link',
                rect: [60, 500, 180, 520],
                setOCGState: { state: ['Toggle', 'ocg-1'], preserveRB: true },
            },
        ];

        await renderPdfAnnotationLayer({
            div,
            page: createMockPage(),
            viewport: createViewport({ scale: 1.5, rotation: 0 }),
            linkService,
            annotations,
            renderForms: false,
        });

        expect(div.getAttribute('data-main-rotation')).toBe('0');
        expect(div.style.width).toBe('900px');
        expect(div.style.height).toBe('1200px');

        const internalSection = div.querySelector<HTMLElement>('section.linkAnnotation[data-annotation-id="10R"]')!;
        expect(internalSection.hasAttribute('data-internal-link')).toBe(true);
        // x: 60/600 = 10%, top: (800 - 720)/800 = 10%, w: 120/600 = 20%, h: 20/800 = 2.5%
        expect(internalSection.style.left).toBe('10%');
        expect(internalSection.style.top).toBe('10%');
        expect(internalSection.style.width).toBe('20%');
        expect(internalSection.style.height).toBe('2.5%');

        const internalAnchor = internalSection.querySelector<HTMLAnchorElement>('a')!;
        expect(internalAnchor.id).toBe(formatPdfAnnotationDomId(ensurePdfPageIdentityScope(div), '10R'));
        expect(internalAnchor.dataset.elementId).toBe('10R');
        expect(internalAnchor.title).toBe('Chapter 2');
        expect(internalAnchor.getAttribute('href')).toBe('#');

        const clickEvent = new MouseEvent('click', { bubbles: true, cancelable: true });
        internalAnchor.dispatchEvent(clickEvent);
        expect(clickEvent.defaultPrevented).toBe(true);
        expect(linkService.goToDestination).toHaveBeenCalledTimes(1);
        expect(linkService.goToDestination).toHaveBeenCalledWith(['chapter-2']);

        const externalAnchor = div.querySelector<HTMLAnchorElement>('a[data-element-id="11R"]')!;
        expect(linkService.addLinkAttributes).toHaveBeenCalledWith(externalAnchor, 'https://example.com/docs', true);
        expect(externalAnchor.dataset.href).toBe('https://example.com/docs');
        expect(externalAnchor.title).toBe('External Docs');

        const mailtoAnchor = div.querySelector<HTMLAnchorElement>('a[data-element-id="12R"]')!;
        expect(linkService.addLinkAttributes).toHaveBeenCalledWith(mailtoAnchor, 'mailto:reader@example.com', false);
        expect(mailtoAnchor.hasAttribute('title')).toBe(false);

        const actionAnchor = div.querySelector<HTMLAnchorElement>('a[data-element-id="13R"]')!;
        actionAnchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        expect(linkService.executeNamedAction).toHaveBeenCalledWith('NextPage');

        const ocgAnchor = div.querySelector<HTMLAnchorElement>('a[data-element-id="14R"]')!;
        ocgAnchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        expect(linkService.executeSetOCGState).toHaveBeenCalledWith({ state: ['Toggle', 'ocg-1'], preserveRB: true });
    });

    it('blocks unsafe URL protocols, unsafe actions, and unsafe hrefs from linkService', async () => {
        const { div } = createLayerHost();
        const hostileLinkService = createLinkService({
            getDestinationHash: () => 'javascript:alert(1)',
            getAnchorUrl: () => 'data:text/html,<script>alert(1)</script>',
            addLinkAttributes: vi.fn((link: HTMLAnchorElement, url: string) => {
                link.href = url;
            }),
        });

        const annotations: IRenderablePdfAnnotation[] = [
            {
                id: 'js-url',
                annotationType: 2,
                rect: [10, 10, 100, 30],
                url: 'javascript:alert(1)',
            },
            {
                id: 'file-url',
                annotationType: 2,
                rect: [10, 40, 100, 60],
                url: 'file:///etc/passwd',
            },
            {
                id: 'data-url',
                annotationType: 2,
                rect: [10, 70, 100, 90],
                url: 'data:text/html,<svg onload=alert(1)>',
            },
            {
                id: 'unsafe-action',
                annotationType: 2,
                rect: [10, 100, 100, 120],
                action: 'JavaScript',
            },
            {
                id: 'launch-action',
                annotationType: 2,
                rect: [10, 130, 100, 150],
                action: 'Launch',
            },
            {
                id: 'hostile-dest-hash',
                annotationType: 2,
                rect: [10, 160, 100, 180],
                dest: 'safe-target',
            },
        ];

        await renderPdfAnnotationLayer({
            div,
            page: createMockPage(),
            viewport: createViewport(),
            linkService: hostileLinkService,
            annotations,
            renderForms: false,
        });

        for (const blockedId of ['js-url', 'file-url', 'data-url', 'unsafe-action', 'launch-action']) {
            const anchor = div.querySelector<HTMLAnchorElement>(`a[data-element-id="${blockedId}"]`)!;
            expect(anchor).not.toBeNull();
            expect(anchor.hasAttribute('href')).toBe(false);
            expect(anchor.getAttribute('role')).toBeNull();
            anchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        }

        expect(hostileLinkService.addLinkAttributes).not.toHaveBeenCalled();
        expect(hostileLinkService.executeNamedAction).not.toHaveBeenCalled();

        const sanitizedDestAnchor = div.querySelector<HTMLAnchorElement>('a[data-element-id="hostile-dest-hash"]')!;
        expect(sanitizedDestAnchor.getAttribute('href')).toBe('#');
    });

    it('lets EVB capture-phase drag suppression cancel internal link activation', async () => {
        const { div } = createLayerHost();
        const linkService = createLinkService();

        await renderPdfAnnotationLayer({
            div,
            page: createMockPage(),
            viewport: createViewport(),
            linkService,
            annotations: [
                {
                    id: 'drag-link',
                    annotationType: 2,
                    rect: [50, 50, 200, 80],
                    dest: ['target-page'],
                },
            ],
            renderForms: false,
        });

        const anchor = div.querySelector<HTMLAnchorElement>('a[data-element-id="drag-link"]')!;
        let dragged = true;
        // Mirrors usePdfAnnotationLayerRenderer's capture-phase suppression bound after render.
        anchor.addEventListener(
            'click',
            (event) => {
                event.preventDefault();
                if (dragged) {
                    event.stopImmediatePropagation();
                }
            },
            { capture: true },
        );

        anchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        expect(linkService.goToDestination).not.toHaveBeenCalled();

        dragged = false;
        anchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        expect(linkService.goToDestination).toHaveBeenCalledTimes(1);
    });

    it('builds scoped objectBoundingBox SVG clipPaths for inset, multi-line, skewed, and Rust-normalized quadPoints', async () => {
        const paneA = createLayerHost();
        const paneB = createLayerHost();
        const linkService = createLinkService();

        const annotations: IRenderablePdfAnnotation[] = [
            // Inset single quad (Z-order TL, TR, BL, BR)
            {
                id: '12R',
                annotationType: 2,
                rect: [100, 600, 300, 700],
                quadPoints: [120, 680, 280, 680, 120, 620, 280, 620],
                dest: ['inset'],
            },
            // Multi-line 2-quad link
            {
                id: '13R',
                annotationType: 2,
                rect: [100, 400, 400, 450],
                quadPoints: [200, 450, 400, 450, 200, 430, 400, 430, 100, 420, 250, 420, 100, 400, 250, 400],
                dest: ['multiline'],
            },
            // Skewed quadrilateral
            {
                id: '14R',
                annotationType: 2,
                rect: [100, 200, 200, 300],
                quadPoints: [120, 290, 190, 270, 110, 230, 180, 210],
                dest: ['skewed'],
            },
            // Full-rect single quad -> no redundant clipPath needed
            {
                id: '15R',
                annotationType: 2,
                rect: [100, 100, 200, 150],
                quadPoints: [100, 150, 200, 150, 100, 100, 200, 100],
                dest: ['full-rect'],
            },
            // Rust normalized MarkerRect quadPoints (0..1 top-left coordinates)
            {
                id: '16R',
                subtype: 'Highlight',
                rect: [60, 40, 300, 80],
                quadPoints: [
                    { left: 0.1, top: 0.9, width: 0.2, height: 0.025 },
                    { left: 0.3, top: 0.925, width: 0.2, height: 0.025 },
                ],
            },
        ];

        await renderPdfAnnotationLayer({
            div: paneA.div,
            page: createMockPage(),
            viewport: createViewport(),
            linkService,
            annotations,
            renderForms: false,
        });
        await renderPdfAnnotationLayer({
            div: paneB.div,
            page: createMockPage(),
            viewport: createViewport(),
            linkService,
            annotations: [annotations[0]!],
            renderForms: false,
        });

        // Pane A and Pane B render the same annotation ID without colliding clipPath IDs.
        const insetA = paneA.div.querySelector<HTMLElement>('section[data-annotation-id="12R"]')!;
        const insetB = paneB.div.querySelector<HTMLElement>('section[data-annotation-id="12R"]')!;
        const clipA = insetA.querySelector<SVGClipPathElement>('clipPath[id], clippath[id]')!;
        const clipB = insetB.querySelector<SVGClipPathElement>('clipPath[id], clippath[id]')!;

        expect(clipA.id).toBeTruthy();
        expect(clipB.id).toBeTruthy();
        expect(clipA.id).not.toBe(clipB.id);
        expect(insetA.style.clipPath).toBe(`url(#${clipA.id})`);
        expect(insetB.style.clipPath).toBe(`url(#${clipB.id})`);
        expect(clipA.getAttribute('clipPathUnits')).toBe('objectBoundingBox');

        const insetRect = clipA.querySelector('rect')!;
        expect(Number(insetRect.getAttribute('x'))).toBeCloseTo(0.1, 4);
        expect(Number(insetRect.getAttribute('y'))).toBeCloseTo(0.2, 4);
        expect(Number(insetRect.getAttribute('width'))).toBeCloseTo(0.8, 4);
        expect(Number(insetRect.getAttribute('height'))).toBeCloseTo(0.6, 4);

        const multiSection = paneA.div.querySelector<HTMLElement>('section[data-annotation-id="13R"]')!;
        expect(multiSection.querySelectorAll('clipPath rect, clippath rect')).toHaveLength(2);

        const skewedSection = paneA.div.querySelector<HTMLElement>('section[data-annotation-id="14R"]')!;
        const polygon = skewedSection.querySelector('polygon')!;
        expect(polygon).not.toBeNull();
        expect(polygon.getAttribute('points')!.trim().split(/\s+/u)).toHaveLength(4);

        const fullRectSection = paneA.div.querySelector<HTMLElement>('section[data-annotation-id="15R"]')!;
        expect(fullRectSection.querySelector('svg.quadrilateralsContainer')).toBeNull();
        expect(fullRectSection.style.clipPath).toBe('');

        const rustHighlight = paneA.div.querySelector<HTMLElement>('section.highlightAnnotation[data-annotation-id="16R"]')!;
        expect(rustHighlight.querySelectorAll('clipPath rect, clippath rect')).toHaveLength(2);
    });

    it('handles non-zero cropped viewBox, excludes off-crop annotations, and updates rotation/scale in place', async () => {
        const { div } = createLayerHost();
        const linkService = createLinkService();
        const croppedViewBox = [50, 100, 450, 600]; // 400 x 500

        const layer = await renderPdfAnnotationLayer({
            div,
            page: createMockPage(croppedViewBox),
            viewport: createViewport({ viewBox: croppedViewBox, scale: 2, rotation: 90 }),
            linkService,
            annotations: [
                {
                    id: 'inside-crop',
                    annotationType: 2,
                    rect: [150, 400, 250, 500],
                    dest: ['inside'],
                },
                {
                    id: 'outside-crop',
                    annotationType: 2,
                    rect: [0, 0, 40, 80],
                    dest: ['outside'],
                },
                {
                    id: 'no-zoom-no-rotate',
                    annotationType: 1,
                    annotationFlags: 8 | 16, // NoZoom | NoRotate
                    rect: [250, 350, 274, 374],
                },
            ],
            renderForms: false,
        });

        expect(div.getAttribute('data-main-rotation')).toBe('90');
        expect(div.style.width).toBe('800px'); // unrotated 400 * 2
        expect(div.style.height).toBe('1000px'); // unrotated 500 * 2

        expect(div.querySelector('[data-annotation-id="outside-crop"]')).toBeNull();

        const inside = div.querySelector<HTMLElement>('[data-annotation-id="inside-crop"]')!;
        // left = (150 - 50)/400 = 25%, top = (600 - 500)/500 = 20%, w = 100/400 = 25%, h = 100/500 = 20%
        expect(inside.style.left).toBe('25%');
        expect(inside.style.top).toBe('20%');
        expect(inside.style.width).toBe('25%');
        expect(inside.style.height).toBe('20%');

        const noZoom = div.querySelector<HTMLElement>('[data-annotation-id="no-zoom-no-rotate"]')!;
        expect(noZoom.classList.contains('norotate')).toBe(true);
        expect(noZoom.style.width).toBe('24px');
        expect(noZoom.style.height).toBe('24px');

        // Updating viewport mutates container rotation & dimensions without tearing down DOM nodes.
        layer.update({ viewport: createViewport({ viewBox: croppedViewBox, scale: 3, rotation: 270 }) });
        expect(div.getAttribute('data-main-rotation')).toBe('270');
        expect(div.style.width).toBe('1200px');
        expect(div.style.height).toBe('1500px');
        expect(div.querySelector('[data-annotation-id="inside-crop"]')).toBe(inside);
    });

    it('mounts own canvases from annotationCanvasMap without mutating the map and preserves order for form widgets', async () => {
        const { div } = createLayerHost();
        const linkService = createLinkService();

        const stampCanvas = document.createElement('canvas');
        const checkedCanvas = document.createElement('canvas');
        checkedCanvas.dataset.canvasName = 'checked';
        const uncheckedCanvas = document.createElement('canvas');
        uncheckedCanvas.dataset.canvasName = 'unchecked';

        const canvasMap = new Map<string, HTMLCanvasElement | HTMLCanvasElement[]>([
            ['stamp-1', stampCanvas],
            ['check-1', [checkedCanvas, uncheckedCanvas]],
        ]);

        await renderPdfAnnotationLayer({
            div,
            page: createMockPage(),
            viewport: createViewport(),
            annotationCanvasMap: canvasMap,
            linkService,
            annotations: [
                {
                    id: 'stamp-1',
                    annotationType: 13,
                    subtype: 'Stamp',
                    hasOwnCanvas: true,
                    rect: [100, 100, 200, 160],
                },
                {
                    id: 'check-1',
                    annotationType: 20,
                    subtype: 'Widget',
                    fieldType: 'Btn',
                    checkBox: true,
                    fieldName: 'agree',
                    fieldValue: 'Yes',
                    hasOwnCanvas: true,
                    rect: [220, 100, 240, 120],
                },
            ],
            renderForms: true,
        });

        expect(canvasMap.size).toBe(2);

        const stampSection = div.querySelector<HTMLElement>('section.stampAnnotation[data-annotation-id="stamp-1"]')!;
        expect(stampSection.classList.contains('hasOwnCanvas')).toBe(true);
        expect(stampSection.contains(stampCanvas)).toBe(true);
        expect(stampCanvas.classList.contains('annotationContent')).toBe(true);

        const checkSection = div.querySelector<HTMLElement>('section.buttonWidgetAnnotation.checkBox[data-annotation-id="check-1"]')!;
        const children = Array.from(checkSection.children);
        expect(children[0]).toBe(checkedCanvas);
        expect(children[1]).toBe(uncheckedCanvas);
        expect(children[2]).toBeInstanceOf(HTMLInputElement);
        expect((children[2] as HTMLInputElement).checked).toBe(true);
    });

    it('respects renderForms=false (EVB default) vs renderForms=true without hidden storage or popup overlays', async () => {
        const { div } = createLayerHost();
        const linkService = createLinkService();

        const annotations: IRenderablePdfAnnotation[] = [
            {
                id: 'tx-1',
                annotationType: 20,
                subtype: 'Widget',
                fieldType: 'Tx',
                fieldName: 'fullName',
                fieldValue: 'Ada Lovelace',
                alternativeText: 'Full Name',
                maxLen: 40,
                textAlignment: 1,
                defaultAppearanceData: { fontSize: 12, fontColor: [10, 20, 30] },
                rect: [50, 700, 250, 725],
            },
            {
                id: 'tx-multi',
                annotationType: 20,
                subtype: 'Widget',
                fieldType: 'Tx',
                fieldName: 'bio',
                fieldValue: 'Line 1\nLine 2',
                multiLine: true,
                readOnly: true,
                rect: [50, 620, 250, 680],
            },
            {
                id: 'ch-1',
                annotationType: 20,
                subtype: 'Widget',
                fieldType: 'Ch',
                fieldName: 'country',
                combo: true,
                fieldValue: 'GB',
                options: [
                    { exportValue: 'US', displayValue: 'United States' },
                    { exportValue: 'GB', displayValue: '<script>United Kingdom</script>' },
                ],
                rect: [50, 560, 200, 585],
            },
            {
                id: 'btn-nav',
                annotationType: 20,
                subtype: 'Widget',
                fieldType: 'Btn',
                pushButton: true,
                fieldName: 'goHome',
                alternativeText: 'Go to cover',
                dest: ['cover'],
                rect: [50, 500, 150, 525],
            },
            {
                id: 'sig-1',
                annotationType: 20,
                subtype: 'Widget',
                fieldType: 'Sig',
                fieldName: 'Signature1',
                rect: [50, 440, 200, 480],
            },
            {
                id: 'popup-1',
                annotationType: 16,
                subtype: 'Popup',
                rect: [50, 350, 250, 420],
                contentsObj: { str: 'Should not duplicate EVB note window' },
            },
        ];

        // 1) EVB default: renderForms=false
        const ownTxCanvas = document.createElement('canvas');
        await renderPdfAnnotationLayer({
            div,
            page: createMockPage(),
            viewport: createViewport(),
            annotationCanvasMap: new Map([['tx-1', ownTxCanvas]]),
            linkService,
            annotations,
            renderForms: false,
        });

        expect(div.querySelectorAll('input, textarea, select')).toHaveLength(0);
        expect(div.querySelector('.popupAnnotation, .commentPopup, .annotationCommentButton, .editToolbar')).toBeNull();
        // Widget with own canvas is mounted non-interactively; widget without own canvas is omitted.
        expect(div.querySelector<HTMLElement>('[data-annotation-id="tx-1"]')?.style.pointerEvents).toBe('none');
        expect(div.querySelector<HTMLElement>('[data-annotation-id="tx-1"]')?.contains(ownTxCanvas)).toBe(true);
        expect(div.querySelector('[data-annotation-id="tx-multi"]')).toBeNull();
        expect(div.querySelector('[data-annotation-id="ch-1"]')).toBeNull();

        // Push button with destination stays navigable even when renderForms=false.
        const pushButtonAnchor = div.querySelector<HTMLAnchorElement>('[data-annotation-id="btn-nav"] a')!;
        expect(pushButtonAnchor.getAttribute('aria-label')).toBe('Go to cover');
        pushButtonAnchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        expect(linkService.goToDestination).toHaveBeenCalledWith(['cover']);

        // 2) Interactive forms mode: renderForms=true
        await renderPdfAnnotationLayer({
            div,
            page: createMockPage(),
            viewport: createViewport(),
            linkService,
            annotations,
            renderForms: true,
        });

        const txInput = div.querySelector<HTMLInputElement>('[data-annotation-id="tx-1"] input')!;
        expect(txInput.value).toBe('Ada Lovelace');
        expect(txInput.maxLength).toBe(40);
        expect(txInput.style.textAlign).toBe('center');
        expect(txInput.getAttribute('aria-label')).toBe('Full Name');

        const txArea = div.querySelector<HTMLTextAreaElement>('[data-annotation-id="tx-multi"] textarea')!;
        expect(txArea.value).toBe('Line 1\nLine 2');
        expect(txArea.disabled).toBe(true);

        const select = div.querySelector<HTMLSelectElement>('[data-annotation-id="ch-1"] select')!;
        expect(select.options).toHaveLength(2);
        expect(select.options[1]!.selected).toBe(true);
        expect(select.options[1]!.textContent).toBe('<script>United Kingdom</script>');
        expect(select.querySelector('script')).toBeNull();

        // Signature widget remains read-only with no editable input.
        expect(div.querySelector('[data-annotation-id="sig-1"] input')).toBeNull();
        expect(div.querySelector('.popupAnnotation')).toBeNull();
    });

    it('renders icons, border styles, hidden/noHTML rules, and cleans up callbacks on re-render and destroy', async () => {
        const { div } = createLayerHost(true);
        const linkService = createLinkService();

        const layer1 = await renderPdfAnnotationLayer({
            div,
            page: createMockPage(),
            viewport: createViewport(),
            linkService,
            annotations: [
                {
                    id: 'link-bordered',
                    annotationType: 2,
                    rect: [50, 700, 150, 720],
                    dest: ['p2'],
                    color: { 0: 255, 1: 0, 2: 0 },
                    borderStyle: { width: 2, style: 2, horizontalCornerRadius: 4, verticalCornerRadius: 4 },
                },
                {
                    id: 'link-hidden-attr',
                    annotationType: 2,
                    rect: [50, 650, 150, 670],
                    dest: ['hidden-dest'],
                    hidden: true,
                },
                {
                    id: 'flag-hidden',
                    annotationType: 2,
                    annotationFlags: 2,
                    rect: [50, 600, 150, 620],
                    dest: ['skipped'],
                },
                {
                    id: 'no-html',
                    annotationType: 20,
                    noHTML: true,
                    rect: [50, 550, 150, 570],
                },
                {
                    id: 'text-note',
                    annotationType: 1,
                    name: 'Comment',
                    hasAppearance: false,
                    contentsObj: { str: 'Margin note' },
                    rect: [50, 500, 74, 524],
                },
                {
                    id: 'file-attach',
                    annotationType: 17,
                    name: 'Paperclip',
                    hasAppearance: false,
                    file: { filename: 'report.csv' },
                    rect: [100, 500, 124, 524],
                },
            ],
            renderForms: false,
            // Unsafe imageResourcesPath must be rejected and fall back to inline SVG data URI.
            imageResourcesPath: 'javascript:alert(1)',
        });

        // Inherited scale CSS vars from host should not be overwritten on div.
        expect(div.style.getPropertyValue('--total-scale-factor')).toBe('');

        const bordered = div.querySelector<HTMLElement>('[data-annotation-id="link-bordered"]')!;
        expect(bordered.classList.contains('hasBorder')).toBe(true);
        expect(bordered.style.borderStyle).toBe('dashed');
        expect(bordered.style.borderColor).toBe('rgb(255, 0, 0)');

        const hiddenSection = div.querySelector<HTMLElement>('[data-annotation-id="link-hidden-attr"]')!;
        expect(hiddenSection.hidden).toBe(true);
        expect(hiddenSection.style.visibility).toBe('hidden');

        expect(div.querySelector('[data-annotation-id="flag-hidden"]')).toBeNull();
        expect(div.querySelector('[data-annotation-id="no-html"]')).toBeNull();

        const textImg = div.querySelector<HTMLImageElement>('[data-annotation-id="text-note"] img')!;
        expect(textImg.src.startsWith('data:image/svg+xml;charset=utf-8,')).toBe(true);
        expect(textImg.alt).toBe('Margin note');

        const attachTrigger = div.querySelector<HTMLElement>('[data-annotation-id="file-attach"] .popupTriggerArea')!;
        expect(attachTrigger.getAttribute('aria-label')).toBe('report.csv');
        expect(attachTrigger.querySelector('img')?.src.startsWith('data:image/svg+xml;charset=utf-8,')).toBe(true);

        // Keep reference to first anchor; re-rendering the same div must abort old listeners.
        const staleAnchor = bordered.querySelector<HTMLAnchorElement>('a')!;
        const layer2 = await renderPdfAnnotationLayer({
            div,
            page: createMockPage(),
            viewport: createViewport(),
            linkService,
            annotations: [
                {
                    id: 'fresh-link',
                    annotationType: 2,
                    rect: [10, 10, 100, 30],
                    dest: ['fresh'],
                },
            ],
            renderForms: false,
        });

        staleAnchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        expect(linkService.goToDestination).not.toHaveBeenCalled();

        // Calling destroy() on the superseded handle must not wipe out layer2.
        layer1.destroy();
        expect(div.querySelector('[data-annotation-id="fresh-link"]')).not.toBeNull();

        const freshAnchor = div.querySelector<HTMLAnchorElement>('a[data-element-id="fresh-link"]')!;
        layer2.destroy();
        expect(div.children).toHaveLength(0);
        freshAnchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        expect(linkService.goToDestination).not.toHaveBeenCalled();

        // destroyPdfAnnotationLayer is idempotent.
        destroyPdfAnnotationLayer(div);
        expect(div.children).toHaveLength(0);
    });

    it('detects inline --total-scale-factor on the parent without forcing getComputedStyle', async () => {
        const { div } = createLayerHost(true);
        const computedStyleSpy = vi.spyOn(window, 'getComputedStyle');

        const layer = await renderPdfAnnotationLayer({
            div,
            page: createMockPage(),
            viewport: createViewport(),
            linkService: createLinkService(),
            annotations: [],
            renderForms: false,
        });

        expect(computedStyleSpy).not.toHaveBeenCalled();
        expect(div.style.getPropertyValue('--total-scale-factor')).toBe('');
        layer.destroy();
    });
});
