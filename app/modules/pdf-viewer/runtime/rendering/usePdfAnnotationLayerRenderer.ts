import type {IPdfAnnotation, IPdfDocument, IPdfPage} from '@app/types/pdfDocument';
import type {MaybeRefOrGetter, Ref} from 'vue';
import {normalizePdfAnnotationId} from '@app/utils/pdfAnnotationRefs';
import type {IPdfLinkService} from '@app/types/pdfLinkService';
import {renderPdfAnnotationLayer, type IPdfAnnotationLayer} from '@app/modules/pdf-viewer/runtime/rendering/createPdfAnnotationLayer';
import {BrowserLogger} from '@app/utils/browserLogger';
import {ensureTouchContextMenuTracking, isTouchContextMenuEvent} from '@app/utils/touchContextMenu';
import {runCoordinatedPdfPageOperation} from '@app/modules/pdf-viewer/engine/pdf-page-render-coordinator/coordinatedPdfPageRender';
import {getShellCapability} from '@app/utils/getShellCapability';
import {normalizeAllowedExternalUrl} from '@contracts/externalUrl';
import {resolveLinkCaption, type IRenderablePdfAnnotation} from './pdf-annotation-layer/annotationTypes';

interface IAnnotationLayerRenderOptions {
    shouldContinue?: () => boolean;
    signal?: AbortSignal | undefined;
}

const LINK_DRAG_THRESHOLD_PX = 5;
// Tracks anchors whose PDF annotation is hidden/OCG-gated or suppressed by EVB,
// mirroring PDF.js's `enableLinkOwnership = contentElement.localName === "a" && !hidden && !oc`.
const ineligibleStructTreeLinkAnchors = new WeakSet<HTMLAnchorElement>();
const boundNativeLinkAnchors = new WeakSet<HTMLAnchorElement>();

interface ICaretPoint {
    node: Node;
    offset: number;
}

function resolveTextLayerCaretAt(viewer: HTMLElement, x: number, y: number): ICaretPoint | null {
    const doc = document as Document & {
        caretPositionFromPoint?: (x: number, y: number) => {offsetNode: Node; offset: number} | null;
        caretRangeFromPoint?: (x: number, y: number) => Range | null;
    };
    let candidate: ICaretPoint | null = null;
    if (typeof doc.caretPositionFromPoint === 'function') {
        const position = doc.caretPositionFromPoint(x, y);
        if (position?.offsetNode) {
            candidate = {
                node: position.offsetNode,
                offset: position.offset,
            };
        }
    } else if (typeof doc.caretRangeFromPoint === 'function') {
        const range = doc.caretRangeFromPoint(x, y);
        if (range) {
            candidate = {
                node: range.startContainer,
                offset: range.startOffset,
            };
        }
    }
    if (!candidate) {
        return null;
    }
    const element = candidate.node.nodeType === Node.ELEMENT_NODE ? (candidate.node as Element) : candidate.node.parentElement;
    if (!element || !viewer.contains(element) || element.closest('.end-of-content')) {
        return null;
    }
    return element.closest('.text-layer, .textLayer') ? candidate : null;
}

function applyTextSelectionRange(selection: Selection, anchor: ICaretPoint, focus: ICaretPoint) {
    if (typeof selection.setBaseAndExtent === 'function') {
        selection.setBaseAndExtent(anchor.node, anchor.offset, focus.node, focus.offset);
        return;
    }
    const range = document.createRange();
    const position = anchor.node.compareDocumentPosition(focus.node);
    const isBackwards = anchor.node === focus.node ? focus.offset < anchor.offset : Boolean(position & Node.DOCUMENT_POSITION_PRECEDING);
    if (isBackwards) {
        range.setStart(focus.node, focus.offset);
        range.setEnd(anchor.node, anchor.offset);
    } else {
        range.setStart(anchor.node, anchor.offset);
        range.setEnd(focus.node, focus.offset);
    }
    selection.removeAllRanges();
    selection.addRange(range);
}

export function isEligibleForStructTreeLinkOwnership(anchor: HTMLAnchorElement) {
    if (ineligibleStructTreeLinkAnchors.has(anchor)) {
        return false;
    }
    const section = anchor.closest<HTMLElement>('.linkAnnotation');
    return Boolean(section && !section.hidden && section.style.visibility !== 'hidden');
}

// A page belongs to one immutable document revision. Share its annotation
// and link-caption read across repaints and linked views.
const parsedPageAnnotations = new WeakMap<IPdfPage, ReturnType<IPdfPage['getAnnotations']>>();

export function getParsedPageAnnotations(pdfPage: IPdfPage) {
    const cached = parsedPageAnnotations.get(pdfPage);
    if (cached) {
        return cached;
    }

    const pending = runCoordinatedPdfPageOperation({
        owner: 'annotation-data',
        pageNumber: pdfPage.pageNumber,
        pdfPage,
        priority: 0,
        operation: () => pdfPage.getAnnotations(),
    }).catch((error: unknown) => {
        parsedPageAnnotations.delete(pdfPage);
        throw error;
    });
    parsedPageAnnotations.set(pdfPage, pending);
    return pending;
}

export function isLinkAnnotation(annotation: IPdfAnnotation) {
    return annotation.annotationType === 2 || (typeof annotation.subtype === 'string' && annotation.subtype.toLowerCase() === 'link');
}

function isPdfDestination(value: unknown): value is string | unknown[] {
    return (typeof value === 'string' && value.trim().length > 0) || Array.isArray(value);
}

function normalizeAccessibleText(value: unknown): string | null {
    if (typeof value !== 'string') {
        return null;
    }
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
}

function hasExistingAccessibleName(anchor: HTMLAnchorElement) {
    return (
        normalizeAccessibleText(anchor.getAttribute('aria-labelledby')) !== null ||
        normalizeAccessibleText(anchor.getAttribute('aria-label')) !== null
    );
}

function bindNativeLinkInteractions(anchor: HTMLAnchorElement, onExternalActivate?: () => void) {
    if (boundNativeLinkAnchors.has(anchor)) {
        return;
    }
    boundNativeLinkAnchors.add(anchor);

    let pointerDownPos: {
        x: number;
        y: number;
    } | null = null;
    let pointerDragged = false;
    let selectionViewer: HTMLElement | null = null;
    let selectionAnchor: ICaretPoint | null = null;
    let clearPointerTimer: ReturnType<typeof setTimeout> | null = null;

    const endLinkDragSelectionMode = () => {
        selectionViewer?.classList.remove('is-link-drag-selecting');
        selectionViewer = null;
        selectionAnchor = null;
    };

    const handleWindowDragStart = (event: DragEvent) => {
        event.preventDefault();
    };

    const removeWindowPointerListeners = () => {
        if (typeof window !== 'undefined') {
            window.removeEventListener('pointermove', handleWindowPointerMove, true);
            window.removeEventListener('pointerup', handleWindowPointerUp, true);
            window.removeEventListener('pointercancel', clearPointerDown, true);
            window.removeEventListener('dragstart', handleWindowDragStart, true);
        }
    };

    const clearPointerDown = () => {
        pointerDownPos = null;
        pointerDragged = false;
        endLinkDragSelectionMode();
        if (clearPointerTimer !== null) {
            clearTimeout(clearPointerTimer);
            clearPointerTimer = null;
        }
        removeWindowPointerListeners();
    };

    const updateDraggedSelection = (clientX: number, clientY: number) => {
        if (!selectionViewer || !pointerDownPos) {
            return;
        }
        const selection = document.getSelection();
        if (!selection) {
            return;
        }
        if (!selectionAnchor) {
            selectionAnchor = resolveTextLayerCaretAt(selectionViewer, pointerDownPos.x, pointerDownPos.y);
        }
        const focus = resolveTextLayerCaretAt(selectionViewer, clientX, clientY);
        if (!selectionAnchor && focus) {
            selectionAnchor = focus;
        }
        if (selectionAnchor && focus) {
            applyTextSelectionRange(selection, selectionAnchor, focus);
        }
    };

    const handleWindowPointerMove = (event: PointerEvent) => {
        if (!pointerDownPos) {
            return;
        }
        if (!pointerDragged) {
            if (Math.hypot(event.clientX - pointerDownPos.x, event.clientY - pointerDownPos.y) <= LINK_DRAG_THRESHOLD_PX) {
                return;
            }
            pointerDragged = true;
            const viewer = anchor.closest<HTMLElement>('.pdfViewer');
            if (
                viewer &&
                viewer.classList.contains('is-text-selection-mode') &&
                !viewer.classList.contains('drag-mode') &&
                !viewer.classList.contains('is-placing-comment')
            ) {
                selectionViewer = viewer;
                selectionViewer.classList.add('is-link-drag-selecting');
            }
        }
        updateDraggedSelection(event.clientX, event.clientY);
    };

    const handleWindowPointerUp = (event: PointerEvent) => {
        if (pointerDragged) {
            updateDraggedSelection(event.clientX, event.clientY);
        }
        endLinkDragSelectionMode();
        removeWindowPointerListeners();
        if (clearPointerTimer !== null) {
            clearTimeout(clearPointerTimer);
        }
        clearPointerTimer = setTimeout(clearPointerDown, 0);
    };

    anchor.addEventListener('pointerdown', (event) => {
        if (event.button !== 0 && event.pointerType !== 'touch') {
            return;
        }
        clearPointerDown();
        pointerDownPos = {
            x: event.clientX,
            y: event.clientY,
        };
        if (typeof window !== 'undefined') {
            window.addEventListener('pointermove', handleWindowPointerMove, true);
            window.addEventListener('pointerup', handleWindowPointerUp, {
                once: true,
                capture: true,
            });
            window.addEventListener('pointercancel', clearPointerDown, {
                once: true,
                capture: true,
            });
            // Linux Chromium can emit dragstart on the newly selected text node
            // after step 1 of a link drag, which dispatches pointercancel on the
            // anchor and aborts selection unless prevented in capture phase.
            window.addEventListener('dragstart', handleWindowDragStart, true);
        }
    });
    anchor.addEventListener('pointercancel', clearPointerDown);

    // Suppress dragged pointer clicks in capture phase before the link action
    // or the external URI click listener runs. Keyboard/AT clicks have no
    // recorded pointerdown position and always activate.
    anchor.addEventListener(
        'click',
        (event) => {
            event.preventDefault();
            const wasDragged =
                pointerDragged ||
                (pointerDownPos !== null &&
                    Math.hypot(event.clientX - pointerDownPos.x, event.clientY - pointerDownPos.y) > LINK_DRAG_THRESHOLD_PX);
            clearPointerDown();
            if (wasDragged) {
                event.stopImmediatePropagation();
            }
        },
        {capture: true},
    );

    anchor.addEventListener('auxclick', (event) => {
        event.preventDefault();
        event.stopImmediatePropagation();
    });
    anchor.addEventListener('contextmenu', (event) => {
        ensureTouchContextMenuTracking();
        if (isTouchContextMenuEvent(event)) {
            return;
        }
        event.preventDefault();
    });
    anchor.draggable = false;
    anchor.addEventListener('dragstart', (event) => {
        event.preventDefault();
    });

    if (onExternalActivate) {
        anchor.addEventListener('click', (event) => {
            event.preventDefault();
            onExternalActivate();
        });
        anchor.addEventListener('keydown', (event) => {
            if ((event.key !== 'Enter' && event.key !== ' ') || event.repeat) {
                return;
            }
            event.preventDefault();
            clearPointerDown();
            onExternalActivate();
        });
        return;
    }

    // Native internal anchors already synthesize one click on Enter; clear any
    // orphaned pointer-down state on Enter and map Space to a single click.
    anchor.addEventListener('keydown', (event) => {
        if (event.key === 'Enter') {
            clearPointerDown();
            return;
        }
        if (event.key !== ' ' || event.repeat) {
            return;
        }
        event.preventDefault();
        clearPointerDown();
        anchor.click();
    });
}

function normalizedIds(ids: ReadonlySet<string> | undefined) {
    const normalized = new Set<string>();
    ids?.forEach((id) => {
        const value = normalizePdfAnnotationId(id);
        if (value) {
            normalized.add(value);
        }
    });
    return normalized;
}

export const usePdfAnnotationLayerRenderer = (deps: {
    numPages: Ref<number>;
    currentPage: Ref<number>;
    pdfDocument: Ref<IPdfDocument | null>;
    hiddenAnnotationIds?: MaybeRefOrGetter<Set<string>>;
    annotationProjectionReady?: MaybeRefOrGetter<boolean>;
    navigateToDestination: (dest: string | unknown[]) => void | Promise<void>;
    scrollToPage?: (pageNumber: number) => void;
}) => {
    const {t} = useTypedI18n();

    // The caller's signal and continuation are the page's one layer owner;
    // a newer render of the page aborts this one through them.
    function shouldContinueLayerRender(options?: IAnnotationLayerRenderOptions) {
        return options?.signal?.aborted !== true && options?.shouldContinue?.() !== false;
    }

    function enhanceNativeLinkAnchors(
        annotationLayerDiv: HTMLElement,
        renderableAnnotations: readonly IPdfAnnotation[],
        hiddenIds: ReadonlySet<string>,
        pageNumber: number,
    ) {
        const linksById = new Map<string, IRenderablePdfAnnotation>();
        for (const candidate of renderableAnnotations) {
            if (!isLinkAnnotation(candidate) || typeof candidate.id !== 'string' || candidate.id.length === 0) {
                continue;
            }
            linksById.set(candidate.id, candidate);
        }
        if (linksById.size === 0) {
            return;
        }
        for (const anchor of annotationLayerDiv.querySelectorAll<HTMLAnchorElement>('.linkAnnotation a[data-element-id]')) {
            const elementId = anchor.dataset.elementId;
            const annotation = elementId ? linksById.get(elementId) : undefined;
            if (!annotation) {
                continue;
            }
            const isHiddenOrGated =
                Boolean(annotation.hidden) || Boolean(annotation.oc) || hiddenIds.has(normalizePdfAnnotationId(annotation.id) ?? '');
            if (isHiddenOrGated) {
                ineligibleStructTreeLinkAnchors.add(anchor);
            }
            const url = typeof annotation.url === 'string' && annotation.url.length > 0 ? annotation.url : null;
            // The Rust reader keeps these labels separate from navigable URLs.
            const blockedLabel = annotation.blockedUrlLabel;
            if (blockedLabel) {
                anchor.setAttribute('role', 'link');
                anchor.tabIndex = 0;
                anchor.setAttribute('aria-label', t('annotations.externalLink', {url: blockedLabel}));
                bindNativeLinkInteractions(anchor, () => {
                    BrowserLogger.warn('pdf-annotation-layer', 'Blocked unsupported annotation link', {pageNumber, url: blockedLabel});
                });
                continue;
            }
            const isSupportedInternal =
                !url && !annotation.action && !annotation.attachment && !annotation.setOCGState && isPdfDestination(annotation.dest);
            if (!url && !isSupportedInternal) {
                continue;
            }
            if (!url) {
                bindNativeLinkInteractions(anchor);
            }
            if (!hasExistingAccessibleName(anchor)) {
                const label =
                    normalizeAccessibleText(annotation.contentsObj?.str) ??
                    normalizeAccessibleText(anchor.getAttribute('title')) ??
                    resolveLinkCaption(annotation) ??
                    (url ? t('annotations.externalLink', {url}) : t('annotations.internalLink'));
                anchor.setAttribute('aria-label', label);
            }
        }
    }

    async function renderAnnotationLayer(
        pdfPage: IPdfPage,
        annotationLayerDiv: HTMLElement,
        viewport: ReturnType<IPdfPage['getViewport']>,
        pageNumber: number,
        annotationCanvasMap?: Map<string, HTMLCanvasElement> | null,
        options?: IAnnotationLayerRenderOptions,
    ): Promise<IPdfAnnotationLayer | null> {
        if (!shouldContinueLayerRender(options)) {
            return null;
        }

        const annotations = await getParsedPageAnnotations(pdfPage);
        if (!shouldContinueLayerRender(options)) {
            return null;
        }

        const hiddenIds = normalizedIds(toValue(deps.hiddenAnnotationIds ?? new Set<string>()));
        const visibleAnnotations =
            hiddenIds.size === 0
                ? annotations
                : annotations.filter(
                      (annotation) =>
                          !hiddenIds.has(normalizePdfAnnotationId(annotation.id) ?? '') || annotationCanvasMap?.has(annotation.id ?? ''),
                  );
        // The writer parse is the authority for which PDF annotations the Vue
        // surface owns. Until it finishes, keep foreign links usable but do
        // not paint any other annotation that may also be mounted by
        // the canonical surface on the next render pass.
        const projectionReady = toValue(deps.annotationProjectionReady ?? true);
        const renderableAnnotations = projectionReady ? visibleAnnotations : visibleAnnotations.filter(isLinkAnnotation);
        const simpleLinkService = {
            pagesCount: deps.numPages.value,
            page: deps.currentPage.value,
            rotation: viewport.rotation,
            isInPresentationMode: false,
            externalLinkEnabled: true,
            goToDestination: async (dest) => {
                await deps.navigateToDestination(dest);
            },
            goToPage: (page) => {
                if (typeof page === 'number') {
                    deps.scrollToPage?.(page);
                }
            },
            goToXY: () => {},
            addLinkAttributes: (link, url, _newWindow?: boolean) => {
                const openLink = () => {
                    const normalizedUrl = normalizeAllowedExternalUrl(url);
                    if (!normalizedUrl) {
                        BrowserLogger.warn('pdf-annotation-layer', 'Blocked unsupported annotation link', {pageNumber, url});
                        return;
                    }
                    void getShellCapability()
                        .openExternal(normalizedUrl)
                        .catch((error) => {
                            BrowserLogger.warn('pdf-annotation-layer', 'Failed to open annotation link', {
                                pageNumber,
                                url: normalizedUrl,
                                error,
                            });
                        });
                };

                link.removeAttribute('href');
                link.removeAttribute('target');
                link.removeAttribute('rel');
                link.setAttribute('role', 'link');
                link.setAttribute('tabindex', '0');
                link.dataset.href = url;
                bindNativeLinkInteractions(link, openLink);
            },
            getDestinationHash: () => '#',
            getAnchorUrl: () => '#',
            setHash: () => {},
            executeNamedAction: () => {},
            executeSetOCGState: () => {},
        } satisfies IPdfLinkService;

        const pageContainer = annotationLayerDiv.closest<HTMLElement>('.page_container');
        const inheritedTotalScale = pageContainer?.style.getPropertyValue('--total-scale-factor').trim().length ? true : undefined;
        const annotationLayer = await renderPdfAnnotationLayer({
            div: annotationLayerDiv,
            page: pdfPage,
            viewport,
            annotationCanvasMap: annotationCanvasMap ?? null,
            linkService: simpleLinkService,
            annotations: renderableAnnotations,
            renderForms: false,
            ...(inheritedTotalScale ? {inheritedTotalScale} : {}),
        });
        if (!shouldContinueLayerRender(options)) {
            annotationLayer.destroy();
            return null;
        }
        annotationLayerDiv.querySelectorAll<HTMLElement>('[data-annotation-id]').forEach((element) => {
            if (hiddenIds.has(normalizePdfAnnotationId(element.dataset.annotationId) ?? '')) {
                element.style.pointerEvents = 'none';
            }
        });
        enhanceNativeLinkAnchors(annotationLayerDiv, renderableAnnotations, hiddenIds, pageNumber);
        return annotationLayer;
    }

    return {renderAnnotationLayer};
};
