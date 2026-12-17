import type { TPageNumber } from '@contracts/pageNumbers';

// Legacy prefix emitted on structure-tree annotation leaves by the reader wire format.
export const PDF_ANNOTATION_ELEMENT_ID_PREFIX = 'pdfjs_internal_id_';

export type TPdfDomIdentityNamespace = 'an' | 'mc' | 'st';

const PDF_PAGE_IDENTITY_SCOPE_DATASET_KEY = 'pdfPageScope';
const PDF_PAGE_IDENTITY_SCOPE_SELECTOR = '[data-pdf-page-scope]';
let nextPdfPageIdentityScopeId = 0;

const annotationLayerClearedListeners = new WeakMap<HTMLElement, Set<() => void>>();

export function allocatePdfPageIdentityScope(): string {
    nextPdfPageIdentityScopeId += 1;
    return String(nextPdfPageIdentityScopeId);
}

/**
 * Resolves or mints the single DOM identity scope shared by one mounted page's
 * text, annotation, and structure layers. Shallow clones used for off-DOM atomic
 * staging inherit `data-pdf-page-scope`; if staging started before the mounted
 * container received a scope, the first committed child layer carries it back.
 */
export function ensurePdfPageIdentityScope(element: HTMLElement | null | undefined, explicitScope?: string): string {
    const normalizedExplicit = typeof explicitScope === 'string' && explicitScope.trim().length > 0 ? explicitScope.trim() : null;
    const pageContainer = element?.closest<HTMLElement>(pdfViewerDomSelectors.pageContainer) ?? null;

    let scope = normalizedExplicit ?? pageContainer?.dataset[PDF_PAGE_IDENTITY_SCOPE_DATASET_KEY] ?? null;
    if (!scope && element) {
        scope = element.dataset[PDF_PAGE_IDENTITY_SCOPE_DATASET_KEY] ?? null;
    }
    if (!scope && pageContainer) {
        scope =
            pageContainer.querySelector<HTMLElement>(PDF_PAGE_IDENTITY_SCOPE_SELECTOR)?.dataset[PDF_PAGE_IDENTITY_SCOPE_DATASET_KEY] ??
            null;
    }
    if (!scope) {
        scope = allocatePdfPageIdentityScope();
    }
    if (pageContainer && pageContainer.dataset[PDF_PAGE_IDENTITY_SCOPE_DATASET_KEY] !== scope) {
        pageContainer.dataset[PDF_PAGE_IDENTITY_SCOPE_DATASET_KEY] = scope;
    }
    if (element && element !== pageContainer && element.dataset[PDF_PAGE_IDENTITY_SCOPE_DATASET_KEY] !== scope) {
        element.dataset[PDF_PAGE_IDENTITY_SCOPE_DATASET_KEY] = scope;
    }
    return scope;
}

/**
 * Strictly injective encoding into safe HTML ID / CSS identifier characters
 * (`[A-Za-z0-9_-]`). Underscore itself is escaped as `_5f_`, and none of the
 * namespace tokens (`an`, `mc`, `st`) is valid hex, so `(scope, namespace, key)`
 * triples map without collision across all string inputs.
 */
function encodePdfDomIdComponent(raw: string): string {
    let encoded = '';
    for (const char of raw) {
        const code = char.codePointAt(0)!;
        if ((code >= 0x30 && code <= 0x39) || (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a) || code === 0x2d) {
            encoded += char;
        } else {
            encoded += `_${code.toString(16)}_`;
        }
    }
    return encoded;
}

export function formatPdfScopedDomId(scope: string, namespace: TPdfDomIdentityNamespace, logicalKey: string): string {
    return `evb_p${encodePdfDomIdComponent(scope)}_${namespace}_${encodePdfDomIdComponent(logicalKey)}`;
}

export function formatPdfAnnotationDomId(scope: string, logicalAnnotationId: string): string {
    return formatPdfScopedDomId(scope, 'an', logicalAnnotationId);
}

export function formatPdfMarkedContentDomId(scope: string, logicalMcid: string): string {
    return formatPdfScopedDomId(scope, 'mc', logicalMcid);
}

export function formatPdfStructNodeDomId(scope: string, sequence: number): string {
    return `evb_p${encodePdfDomIdComponent(scope)}_st_${String(sequence)}`;
}

/**
 * Strips the legacy `pdfjs_internal_id_` wire prefix at most once.
 * Call only for typed annotation leaves (`type === 'annotation'`).
 */
export function normalizeLegacyAnnotationLeafId(rawId: string): string | null {
    if (rawId.length === 0) {
        return null;
    }
    if (rawId.startsWith(PDF_ANNOTATION_ELEMENT_ID_PREFIX)) {
        const stripped = rawId.slice(PDF_ANNOTATION_ELEMENT_ID_PREFIX.length);
        return stripped.length > 0 ? stripped : null;
    }
    return rawId;
}

export function registerPdfAnnotationLayerClearedListener(pageContainer: HTMLElement, listener: () => void): () => void {
    let listeners = annotationLayerClearedListeners.get(pageContainer);
    if (!listeners) {
        listeners = new Set();
        annotationLayerClearedListeners.set(pageContainer, listeners);
    }
    listeners.add(listener);
    return () => {
        const current = annotationLayerClearedListeners.get(pageContainer);
        if (!current) {
            return;
        }
        current.delete(listener);
        if (current.size === 0) {
            annotationLayerClearedListeners.delete(pageContainer);
        }
    };
}

export function notifyPdfAnnotationLayerCleared(annotationLayerDiv: HTMLElement): void {
    const pageContainer = annotationLayerDiv.closest<HTMLElement>(pdfViewerDomSelectors.pageContainer);
    if (!pageContainer) {
        return;
    }
    const listeners = annotationLayerClearedListeners.get(pageContainer);
    if (!listeners) {
        return;
    }
    for (const listener of [...listeners]) {
        listener();
    }
}

export const pdfViewerDomClasses = {
    pageContainer: 'page_container',
    renderedPageContainer: 'page_container--rendered',
    pageCanvas: 'page_canvas',
    textLayer: 'text-layer',
    textLayerLegacy: 'textLayer',
    annotationLayer: 'annotation-layer',
    annotationLayerLegacy: 'annotationLayer',
    pageSkeleton: 'document-page-skeleton',
} as const;

export const pdfViewerDomSelectors = {
    pageContainer: `.${pdfViewerDomClasses.pageContainer}`,
    renderedPageContainer: `.${pdfViewerDomClasses.renderedPageContainer}`,
    pageCanvas: `.${pdfViewerDomClasses.pageCanvas}`,
    pageCanvasElement: `.${pdfViewerDomClasses.pageCanvas} canvas`,
    textLayer: `.${pdfViewerDomClasses.textLayer}`,
    textLayerAny: `.${pdfViewerDomClasses.textLayer}, .${pdfViewerDomClasses.textLayerLegacy}`,
    annotationLayer: `.${pdfViewerDomClasses.annotationLayer}`,
    annotationLayerAny: `.${pdfViewerDomClasses.annotationLayer}, .${pdfViewerDomClasses.annotationLayerLegacy}`,
    pageSkeleton: `.${pdfViewerDomClasses.pageSkeleton}`,
} as const;

function getPdfPageContainerSelector(pageNumber: TPageNumber) {
    return `${pdfViewerDomSelectors.pageContainer}[data-page="${pageNumber}"]`;
}

export function findPdfPageContainer(root: ParentNode | null | undefined, pageNumber: TPageNumber) {
    return root?.querySelector<HTMLElement>(getPdfPageContainerSelector(pageNumber)) ?? null;
}
