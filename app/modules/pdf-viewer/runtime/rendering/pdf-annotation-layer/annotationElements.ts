import { inspectAllowedExternalUrl } from '@contracts/externalUrl';
import { appendQuadClipPath, applyAnnotationBorderStyle, extractQuadClipShapes, type IPdfRect } from './annotationGeometry';
import { resolveAnnotationIconSrc } from './annotationIcons';
import {
    SAFE_PDF_NAMED_ACTIONS,
    resolveAnnotationContents,
    resolveAnnotationId,
    resolveLinkCaption,
    type IAnnotationRenderContext,
    type IRenderablePdfAnnotation,
    type TAnnotationElementKind,
} from './annotationTypes';

const FIELD_FLAG_PUSHBUTTON = 1 << 16;

const STATIC_KIND_CLASS_NAMES: ReadonlyMap<TAnnotationElementKind, string> = new Map([
    ['freetext', 'freeTextAnnotation'],
    ['line', 'lineAnnotation'],
    ['square', 'squareAnnotation'],
    ['circle', 'circleAnnotation'],
    ['polygon', 'polygonAnnotation'],
    ['polyline', 'polylineAnnotation'],
    ['highlight', 'highlightAnnotation'],
    ['underline', 'underlineAnnotation'],
    ['squiggly', 'squigglyAnnotation'],
    ['strikeout', 'strikeoutAnnotation'],
    ['stamp', 'stampAnnotation'],
    ['caret', 'caretAnnotation'],
    ['ink', 'inkAnnotation'],
]);

const MARKUP_KINDS: ReadonlySet<TAnnotationElementKind> = new Set(['highlight', 'underline', 'squiggly', 'strikeout']);

export function isPdfDestination(value: unknown): value is string | unknown[] {
    return (typeof value === 'string' && value.trim().length > 0) || (Array.isArray(value) && value.length > 0);
}

function normalizeText(value: unknown): string | null {
    if (typeof value !== 'string') {
        return null;
    }
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
}

function sanitizeSafeAnchorHref(rawHref: unknown): string {
    if (typeof rawHref !== 'string') {
        return '#';
    }
    const trimmed = rawHref.trim();
    if (trimmed.length === 0 || trimmed.startsWith('#')) {
        return trimmed || '#';
    }
    const decision = inspectAllowedExternalUrl(trimmed);
    return decision.ok ? decision.normalizedUrl : '#';
}

function assignElementIdentity(element: HTMLElement, annotationId: string | undefined, context: IAnnotationRenderContext): void {
    if (!annotationId) {
        return;
    }
    const domId = context.allocateElementDomId(annotationId);
    if (domId) {
        element.id = domId;
    }
    element.setAttribute('data-element-id', annotationId);
}

function hasNavigableLinkTarget(annotation: IRenderablePdfAnnotation): boolean {
    if (typeof annotation.url === 'string' && inspectAllowedExternalUrl(annotation.url).ok) {
        return true;
    }
    if (isPdfDestination(annotation.dest)) {
        return true;
    }
    if (typeof annotation.action === 'string' && SAFE_PDF_NAMED_ACTIONS.has(annotation.action)) {
        return true;
    }
    return Boolean(annotation.setOCGState && Array.isArray(annotation.setOCGState.state) && annotation.setOCGState.state.length > 0);
}

function bindLinkAnchor(
    section: HTMLElement,
    anchor: HTMLAnchorElement,
    annotation: IRenderablePdfAnnotation,
    context: IAnnotationRenderContext,
): void {
    const annotationId = resolveAnnotationId(annotation);
    assignElementIdentity(anchor, annotationId, context);
    anchor.draggable = false;

    const overlaidText = resolveLinkCaption(annotation);
    const rawUrl = typeof annotation.url === 'string' ? annotation.url.trim() : '';

    if (rawUrl.length > 0) {
        const decision = inspectAllowedExternalUrl(rawUrl);
        if (decision.ok && context.linkService.externalLinkEnabled !== false) {
            context.linkService.addLinkAttributes(anchor, rawUrl, Boolean(annotation.newWindow));
            // Defensive guard if a caller's linkService set a disallowed href scheme.
            const assignedHref = anchor.getAttribute('href');
            if (assignedHref !== null && !assignedHref.startsWith('#') && !inspectAllowedExternalUrl(assignedHref).ok) {
                anchor.removeAttribute('href');
            }
            if (overlaidText && !anchor.hasAttribute('title')) {
                anchor.title = overlaidText;
            }
        }
        return;
    }

    if (isPdfDestination(annotation.dest)) {
        const dest = annotation.dest;
        section.setAttribute('data-internal-link', '');
        anchor.href = sanitizeSafeAnchorHref(context.linkService.getDestinationHash(dest));
        if (overlaidText) {
            anchor.title = overlaidText;
        }
        anchor.addEventListener(
            'click',
            (event) => {
                event.preventDefault();
                void Promise.resolve(context.linkService.goToDestination(dest)).catch(() => {});
            },
            { signal: context.signal },
        );
        return;
    }

    if (typeof annotation.action === 'string' && SAFE_PDF_NAMED_ACTIONS.has(annotation.action)) {
        const action = annotation.action;
        section.setAttribute('data-internal-link', '');
        anchor.href = sanitizeSafeAnchorHref(context.linkService.getAnchorUrl(''));
        if (overlaidText) {
            anchor.title = overlaidText;
        }
        anchor.addEventListener(
            'click',
            (event) => {
                event.preventDefault();
                context.linkService.executeNamedAction(action);
            },
            { signal: context.signal },
        );
        return;
    }

    if (annotation.setOCGState && Array.isArray(annotation.setOCGState.state) && annotation.setOCGState.state.length > 0) {
        const ocgState = annotation.setOCGState;
        section.setAttribute('data-internal-link', '');
        anchor.href = sanitizeSafeAnchorHref(context.linkService.getAnchorUrl(''));
        if (overlaidText) {
            anchor.title = overlaidText;
        }
        anchor.addEventListener(
            'click',
            (event) => {
                event.preventDefault();
                context.linkService.executeSetOCGState(ocgState);
            },
            { signal: context.signal },
        );
    }
}

export function renderLinkAnnotationElement(
    section: HTMLElement,
    annotation: IRenderablePdfAnnotation,
    rect: IPdfRect,
    context: IAnnotationRenderContext,
): void {
    section.classList.add('linkAnnotation');
    applyAnnotationBorderStyle(section, annotation);

    const quadShapes = extractQuadClipShapes(annotation.quadPoints, rect, context.dontFlip, context.pageBounds);
    if (quadShapes.length > 0) {
        appendQuadClipPath(section, context.doc, quadShapes, context.allocateClipPathId());
    }

    const anchor = context.doc.createElement('a');
    bindLinkAnchor(section, anchor, annotation, context);
    section.append(anchor);
}

function resolveFieldFlags(annotation: IRenderablePdfAnnotation): number {
    return typeof annotation.fieldFlags === 'number' && Number.isFinite(annotation.fieldFlags) ? annotation.fieldFlags : 0;
}

function resolveWidgetLabel(annotation: IRenderablePdfAnnotation): string | null {
    return normalizeText(annotation.alternativeText) ?? resolveAnnotationContents(annotation) ?? normalizeText(annotation.fieldName);
}

export function renderWidgetAnnotationElement(
    section: HTMLElement,
    annotation: IRenderablePdfAnnotation,
    context: IAnnotationRenderContext,
): boolean {
    const fieldType = typeof annotation.fieldType === 'string' ? annotation.fieldType.trim() : '';
    const flags = resolveFieldFlags(annotation);
    const isPushButton = fieldType === 'Btn' && (Boolean(annotation.pushButton) || (flags & FIELD_FLAG_PUSHBUTTON) !== 0);

    // Push buttons with safe destinations/URLs remain navigable while non-navigable
    // widgets stay painted on the page raster.
    if (isPushButton && hasNavigableLinkTarget(annotation)) {
        section.classList.add('buttonWidgetAnnotation', 'pushButton');
        const label = resolveWidgetLabel(annotation);
        const anchor = context.doc.createElement('a');
        bindLinkAnchor(section, anchor, annotation, context);
        if (label && !anchor.hasAttribute('aria-label')) {
            anchor.setAttribute('aria-label', label);
        }
        section.append(anchor);
        return true;
    }

    return false;
}

export function renderIconAnnotationElement(
    section: HTMLElement,
    annotation: IRenderablePdfAnnotation,
    kind: 'text' | 'fileattachment',
    context: IAnnotationRenderContext,
): void {
    section.classList.add(kind === 'text' ? 'textAnnotation' : 'fileAttachmentAnnotation');

    const contents = resolveAnnotationContents(annotation);
    const filename = normalizeText(annotation.file?.filename);

    if (kind === 'text') {
        if (annotation.hasAppearance !== true) {
            const img = context.doc.createElement('img');
            img.src = resolveAnnotationIconSrc('text', annotation.name, context.imageResourcesPath);
            img.alt = contents ?? normalizeText(annotation.name) ?? 'Text annotation';
            img.draggable = false;
            section.append(img);
        }
        return;
    }

    const trigger = context.doc.createElement('div');
    trigger.className = 'popupTriggerArea';
    const label = filename ?? contents ?? 'File attachment';
    trigger.setAttribute('role', 'img');
    trigger.setAttribute('aria-label', label);
    trigger.title = label;

    if (annotation.hasAppearance !== true) {
        const img = context.doc.createElement('img');
        img.src = resolveAnnotationIconSrc('fileattachment', annotation.name, context.imageResourcesPath);
        img.alt = '';
        img.setAttribute('aria-hidden', 'true');
        img.draggable = false;
        trigger.append(img);
    }
    section.append(trigger);
}

export function renderStaticAnnotationElement(
    section: HTMLElement,
    annotation: IRenderablePdfAnnotation,
    kind: TAnnotationElementKind,
    rect: IPdfRect,
    context: IAnnotationRenderContext,
): void {
    const className = STATIC_KIND_CLASS_NAMES.get(kind);
    if (className) {
        section.classList.add(className);
    }

    applyAnnotationBorderStyle(section, annotation);

    if (MARKUP_KINDS.has(kind)) {
        const quadShapes = extractQuadClipShapes(annotation.quadPoints, rect, context.dontFlip, context.pageBounds);
        if (quadShapes.length > 0) {
            appendQuadClipPath(section, context.doc, quadShapes, context.allocateClipPathId());
        }
    }
}
