import {
    ensurePdfPageIdentityScope,
    formatPdfAnnotationDomId,
    notifyPdfAnnotationLayerCleared,
} from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import type { IPdfViewport } from '@app/types/pdfDocument';
import {
    renderIconAnnotationElement,
    renderLinkAnnotationElement,
    renderStaticAnnotationElement,
    renderWidgetAnnotationElement,
} from './pdf-annotation-layer/annotationElements';
import {
    computeSectionPercentBox,
    doesRectIntersectPageBounds,
    formatCssNumber,
    normalizeQuarterRotation,
    resolveAnnotationRect,
    resolvePageBounds,
    resolveTotalScale,
} from './pdf-annotation-layer/annotationGeometry';
import { sanitizeImageResourcesPath } from './pdf-annotation-layer/annotationIcons';
import {
    PDF_ANNOTATION_FLAG,
    resolveAnnotationId,
    resolveAnnotationKind,
    type IAnnotationRenderContext,
    type IPageBounds,
    type IPdfAnnotationLayer,
    type IPdfAnnotationLayerUpdateOptions,
    type IRenderPdfAnnotationLayerOptions,
    type IRenderablePdfAnnotation,
} from './pdf-annotation-layer/annotationTypes';

export type {
    IPdfAnnotationBorderStyle,
    IPdfAnnotationChoiceOption,
    IPdfAnnotationDefaultAppearance,
    IPdfAnnotationFileInfo,
    IPdfAnnotationLayer,
    IPdfAnnotationLayerUpdateOptions,
    IPdfAnnotationOcgStateAction,
    IPdfAnnotationQuadBox,
    IPdfAnnotationTextObject,
    IRenderPdfAnnotationLayerOptions,
    IRenderablePdfAnnotation,
    TAnnotationCanvasMap,
    TAnnotationCanvasMapEntry,
    TAnnotationColorValue,
    TAnnotationElementKind,
    TAnnotationQuadPointsInput,
} from './pdf-annotation-layer/annotationTypes';

interface IActiveAnnotationLayerState {
    readonly controller: AbortController;
    readonly ownsScaleCssVars: boolean;
}

const activeAnnotationLayers = new WeakMap<HTMLElement, IActiveAnnotationLayerState>();
let nextClipPathScopeId = 0;

function hasInheritedTotalScale(container: HTMLElement): boolean {
    const parent = container.parentElement;
    if (!parent) {
        return false;
    }
    // Check inline custom property first to avoid forcing a synchronous
    // Blink style recalc across freshly mounted text-layer spans.
    if (parent.style.getPropertyValue('--total-scale-factor').trim().length > 0) {
        return true;
    }
    const view = container.ownerDocument?.defaultView;
    if (!view || typeof view.getComputedStyle !== 'function') {
        return false;
    }
    const raw = view.getComputedStyle(parent).getPropertyValue('--total-scale-factor').trim();
    return raw.length > 0;
}

function syncContainerViewport(container: HTMLElement, viewport: IPdfViewport, bounds: IPageBounds, ownsScaleCssVars: boolean): void {
    const rotation = normalizeQuarterRotation(viewport.rotation);
    container.setAttribute('data-main-rotation', String(rotation));

    const { scaleFactor, userUnit, totalScaleFactor } = resolveTotalScale(viewport);
    if (ownsScaleCssVars) {
        container.style.setProperty('--scale-factor', String(scaleFactor));
        container.style.setProperty('--user-unit', String(userUnit));
        container.style.setProperty('--total-scale-factor', String(totalScaleFactor));
    }

    container.style.width = `${formatCssNumber(bounds.pageWidth * totalScaleFactor, 4)}px`;
    container.style.height = `${formatCssNumber(bounds.pageHeight * totalScaleFactor, 4)}px`;
}

function cleanupActiveLayer(container: HTMLElement, expectedState?: IActiveAnnotationLayerState): void {
    const active = activeAnnotationLayers.get(container);
    if (!active || (expectedState !== undefined && active !== expectedState)) {
        return;
    }
    activeAnnotationLayers.delete(container);
    active.controller.abort();
    container.replaceChildren();
    notifyPdfAnnotationLayerCleared(container);
    if (active.ownsScaleCssVars) {
        container.style.removeProperty('--scale-factor');
        container.style.removeProperty('--user-unit');
        container.style.removeProperty('--total-scale-factor');
    }
}

export function destroyPdfAnnotationLayer(div: HTMLElement): void {
    cleanupActiveLayer(div);
}

function shouldSkipAnnotation(annotation: IRenderablePdfAnnotation): boolean {
    if (annotation.noHTML === true) {
        return true;
    }
    const flags =
        typeof annotation.annotationFlags === 'number' && Number.isFinite(annotation.annotationFlags) ? annotation.annotationFlags : 0;
    if ((flags & PDF_ANNOTATION_FLAG.HIDDEN) !== 0 || (flags & PDF_ANNOTATION_FLAG.NOVIEW) !== 0) {
        return true;
    }
    return false;
}

/**
 * Builds the DOM annotation layer from the viewer annotation contract.
 *
 * Positions annotations in unrotated page-percentage coordinates matching EVB's
 * CSS `[data-main-rotation]` transform pipeline, owns DOM and listener cleanup
 * per container, enforces strict URL/action safety, and leaves annotation
 * editing and comment state exclusively to the EVB store.
 */
export async function renderPdfAnnotationLayer({
    div,
    page,
    viewport,
    annotationCanvasMap = null,
    linkService,
    annotations,
    renderForms = false,
    imageResourcesPath,
    identityScope,
}: IRenderPdfAnnotationLayerOptions): Promise<IPdfAnnotationLayer> {
    // Abort any prior render's callbacks and clear stale DOM owned by this container.
    cleanupActiveLayer(div);

    const controller = new AbortController();
    const ownsScaleCssVars = !hasInheritedTotalScale(div);
    const layerState: IActiveAnnotationLayerState = {
        controller,
        ownsScaleCssVars,
    };
    activeAnnotationLayers.set(div, layerState);

    let currentViewport = viewport;
    let currentBounds = resolvePageBounds(currentViewport, page);
    syncContainerViewport(div, currentViewport, currentBounds, ownsScaleCssVars);

    const doc = div.ownerDocument;
    const scopeId = ++nextClipPathScopeId;
    let clipIndex = 0;
    const pageIdentityScope = ensurePdfPageIdentityScope(div, identityScope);
    const assignedAnnotationDomIds = new Set<string>();

    const context: IAnnotationRenderContext = {
        doc,
        linkService,
        annotationCanvasMap: annotationCanvasMap ?? null,
        renderForms: Boolean(renderForms),
        imageResourcesPath: sanitizeImageResourcesPath(imageResourcesPath),
        signal: controller.signal,
        pageBounds: currentBounds,
        dontFlip: currentViewport.dontFlip === true,
        allocateClipPathId: () => `clippath_evb_${scopeId}_${++clipIndex}`,
        allocateElementDomId: (annotationId: string) => {
            const domId = formatPdfAnnotationDomId(pageIdentityScope, annotationId);
            if (assignedAnnotationDomIds.has(domId)) {
                return null;
            }
            assignedAnnotationDomIds.add(domId);
            return domId;
        },
    };

    const fragment = doc.createDocumentFragment();
    const { userUnit } = resolveTotalScale(currentViewport);

    for (const annotation of annotations) {
        if (shouldSkipAnnotation(annotation)) {
            continue;
        }

        const kind = resolveAnnotationKind(annotation);
        // EVB owns comment popups via its sidebar and note windows; never emit
        // duplicate popup overlays.
        if (kind === 'popup') {
            continue;
        }

        const rect = resolveAnnotationRect(annotation, currentBounds);
        if (!rect || !doesRectIntersectPageBounds(rect, currentBounds)) {
            continue;
        }

        const section = doc.createElement('section');
        const annotationId = resolveAnnotationId(annotation);
        if (annotationId) {
            section.dataset.annotationId = annotationId;
        }

        const flags =
            typeof annotation.annotationFlags === 'number' && Number.isFinite(annotation.annotationFlags) ? annotation.annotationFlags : 0;
        const isNoRotate =
            annotation.noRotate !== undefined
                ? annotation.noRotate === true
                : (flags & PDF_ANNOTATION_FLAG.NOROTATE) !== 0 || kind === 'text';
        const isNoZoom = (flags & PDF_ANNOTATION_FLAG.NOZOOM) !== 0;

        if (isNoRotate) {
            section.classList.add('norotate');
        }
        if (typeof annotation.rotation === 'number' && Number.isFinite(annotation.rotation)) {
            const annRotation = normalizeQuarterRotation(annotation.rotation);
            if (annRotation !== 0) {
                section.dataset.annotationRotation = String(annRotation);
            }
        }

        const box = computeSectionPercentBox(rect, currentBounds, context.dontFlip);
        section.style.left = `${formatCssNumber(box.leftPct, 4)}%`;
        section.style.top = `${formatCssNumber(box.topPct, 4)}%`;
        if (isNoZoom) {
            section.style.width = `${formatCssNumber(box.widthPdf * userUnit, 4)}px`;
            section.style.height = `${formatCssNumber(box.heightPdf * userUnit, 4)}px`;
        } else {
            section.style.width = `${formatCssNumber(box.widthPct, 4)}%`;
            section.style.height = `${formatCssNumber(box.heightPct, 4)}%`;
        }

        if (annotation.hidden === true) {
            section.hidden = true;
            section.style.visibility = 'hidden';
        }

        if (kind === 'link') {
            renderLinkAnnotationElement(section, annotation, rect, context);
        } else if (kind === 'widget') {
            if (!renderWidgetAnnotationElement(section, annotation, rect, context)) {
                continue;
            }
        } else if (kind === 'text' || kind === 'fileattachment') {
            renderIconAnnotationElement(section, annotation, kind, context);
        } else {
            renderStaticAnnotationElement(section, annotation, kind, rect, context);
        }

        fragment.append(section);
    }

    div.append(fragment);

    return {
        div,
        update(updateOptions: IPdfAnnotationLayerUpdateOptions): void {
            if (activeAnnotationLayers.get(div) !== layerState) {
                return;
            }
            currentViewport = updateOptions.viewport;
            currentBounds = resolvePageBounds(currentViewport, page);
            syncContainerViewport(div, currentViewport, currentBounds, ownsScaleCssVars);
        },
        destroy(): void {
            cleanupActiveLayer(div, layerState);
        },
    };
}
