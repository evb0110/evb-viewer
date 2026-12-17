import {
    allocatePdfPageIdentityScope,
    formatPdfAnnotationDomId,
    formatPdfMarkedContentDomId,
    formatPdfStructNodeDomId,
    normalizeLegacyAnnotationLeafId,
    PDF_ANNOTATION_ELEMENT_ID_PREFIX,
} from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import type { IPdfPage } from '@app/types/pdfDocument';

export interface IPdfStructTreeAriaOptions {
    enableLinkOwnership?: boolean | undefined;
}

export interface IPdfStructTreeReconcileOptions {
    isLinkEligible?: ((anchor: HTMLAnchorElement) => boolean) | undefined;
}

export interface IPdfStructTreeLayer {
    readonly identityScope: string;
    render(): Promise<HTMLElement | null>;
    updateTextLayer(textLayer: HTMLElement): void;
    reconcileAnnotations?(annotationLayer: HTMLElement | null, options?: IPdfStructTreeReconcileOptions): Promise<void>;
    clearAnnotationOwnership?(): void;
    getAriaAttributes?(annotationId: string, options?: IPdfStructTreeAriaOptions): Promise<Map<string, string> | null | undefined>;
}

export interface ICreatePdfStructTreeLayerOptions {
    page: IPdfPage;
    rawDims?: object | undefined;
    identityScope?: string | undefined;
}

export interface IPdfStructTreeRawDims {
    readonly pageWidth: number;
    readonly pageHeight: number;
    readonly pageX: number;
    readonly pageY: number;
}

export interface IPdfStructTreeContent {
    readonly type: string;
    readonly id?: string | undefined;
}

export interface IPdfStructTreeNode {
    readonly role?: string | undefined;
    readonly children?: ReadonlyArray<IPdfStructTreeNode | IPdfStructTreeContent> | undefined;
    readonly alt?: string | undefined;
    readonly actualText?: string | undefined;
    readonly lang?: string | undefined;
    readonly bbox?: readonly number[] | undefined;
    readonly structId?: string | undefined;
    readonly rowSpan?: number | undefined;
    readonly colSpan?: number | undefined;
    readonly headers?: readonly string[] | undefined;
    readonly scope?: string | undefined;
    readonly short?: string | undefined;
    readonly summary?: string | undefined;
}

export type TPdfStructTreeChild = IPdfStructTreeNode | IPdfStructTreeContent;

const MAX_STRUCT_TREE_DEPTH = 128;
const MAX_STRUCT_TREE_NODES = 100_000;
const MAX_TABLE_SPAN = 10_000;
const MAX_HEADING_LEVEL = 100;
const HEADING_ROLE_PATTERN = /^H([1-9]\d*)$/u;
const WHITESPACE_PATTERN = /\s/u;

function hasControlChar(value: string): boolean {
    for (let index = 0; index < value.length; index += 1) {
        const code = value.charCodeAt(index);
        if (code <= 0x1f || code === 0x7f) {
            return true;
        }
    }
    return false;
}

interface ILinkOwnedCandidate {
    readonly id: string;
    readonly element: HTMLSpanElement;
}

interface ILinkOwnershipState {
    activeOwnerAnnotationId: string | null;
    readonly ownerElement: HTMLSpanElement;
    readonly alt: string | null;
    readonly ownedCandidates: readonly ILinkOwnedCandidate[];
}

interface IAnnotationAriaRecord {
    readonly logicalId: string;
    readonly scopedDomId: string;
    readonly leafElement: HTMLSpanElement;
    readonly ownerElement: HTMLSpanElement;
    readonly isLink: boolean;
    readonly alt: string | null;
    readonly lang: string | null;
    readonly ownedCandidates: readonly ILinkOwnedCandidate[];
    readonly linkOwnershipState: ILinkOwnershipState | null;
}

interface IContentOwnershipBinding {
    readonly element: HTMLSpanElement;
    readonly domIds: readonly string[];
}

interface IFigureTextLayerBox {
    readonly mcid: string;
    readonly bbox: readonly [number, number, number, number];
    readonly alt: string | null;
    readonly lang: string | null;
}

interface IPendingHeaderRef {
    readonly element: HTMLSpanElement;
    readonly headers: readonly string[];
}

interface IAnnotationLeafRef {
    readonly id: string;
    readonly domId: string;
    readonly leafElement: HTMLSpanElement;
    readonly fallbackAlt: string | null;
    readonly fallbackLang: string | null;
}

type TBuiltChildPart =
    | { readonly kind: 'content'; readonly id: string; readonly domId: string }
    | { readonly kind: 'annotation'; readonly id: string; readonly domId: string }
    | {
          readonly kind: 'element';
          readonly element: HTMLSpanElement;
          readonly firstContentId: string | null;
          readonly bubbledAnnotations: readonly IAnnotationLeafRef[];
      };

interface IBuildFrame {
    readonly node: Record<string, unknown>;
    readonly depth: number;
    readonly parentFrame: IBuildFrame | null;
    readonly role: string;
    readonly ariaRole: string | null;
    readonly headingLevel: number | null;
    readonly alt: string | null;
    readonly actualText: string | null;
    readonly lang: string | null;
    readonly summary: string | null;
    readonly short: string | null;
    readonly structId: string | null;
    readonly rowSpan: number | null;
    readonly colSpan: number | null;
    readonly headers: readonly string[] | null;
    readonly bbox: readonly [number, number, number, number] | null;
    readonly isRoot: boolean;
    readonly isLink: boolean;
    readonly isFigure: boolean;
    readonly isWrapperForLink: boolean;
    readonly childItems: readonly unknown[];
    childIndex: number;
    readonly builtParts: TBuiltChildPart[];
    hasSemanticContent: boolean;
}

function isRecord(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isFiniteNumber(value: unknown): value is number {
    return typeof value === 'number' && Number.isFinite(value);
}

function normalizeTextValue(value: unknown): string | null {
    if (typeof value !== 'string') {
        return null;
    }
    return value.trim().length > 0 ? value : null;
}

function normalizeLangValue(value: unknown): string | null {
    if (typeof value !== 'string') {
        return null;
    }
    const trimmed = value.trim();
    if (trimmed.length === 0 || hasControlChar(trimmed)) {
        return null;
    }
    return trimmed;
}

function normalizeIdRef(value: unknown): string | null {
    if (typeof value !== 'string') {
        return null;
    }
    const trimmed = value.trim();
    if (trimmed.length === 0 || WHITESPACE_PATTERN.test(trimmed) || hasControlChar(trimmed)) {
        return null;
    }
    return trimmed;
}

function normalizeSpanCount(value: unknown): number | null {
    if (!isFiniteNumber(value) || !Number.isInteger(value)) {
        return null;
    }
    if (value < 2 || value > MAX_TABLE_SPAN) {
        return null;
    }
    return value;
}

function normalizeHeaders(value: unknown): readonly string[] | null {
    if (!Array.isArray(value) || value.length === 0) {
        return null;
    }
    const result: string[] = [];
    for (const entry of value) {
        if (typeof entry === 'string' && entry.trim().length > 0) {
            result.push(entry);
        }
    }
    return result.length > 0 ? result : null;
}

function normalizeBbox(value: unknown): readonly [number, number, number, number] | null {
    if (!Array.isArray(value) || value.length < 4) {
        return null;
    }
    const x1 = value[0];
    const y1 = value[1];
    const x2 = value[2];
    const y2 = value[3];
    if (!isFiniteNumber(x1) || !isFiniteNumber(y1) || !isFiniteNumber(x2) || !isFiniteNumber(y2)) {
        return null;
    }
    if (x1 === x2 || y1 === y2) {
        return null;
    }
    return [x1, y1, x2, y2];
}

function resolveRawDims(rawDims: object | undefined): IPdfStructTreeRawDims | null {
    if (!isRecord(rawDims)) {
        return null;
    }
    const pageWidth = rawDims.pageWidth;
    const pageHeight = rawDims.pageHeight;
    if (!isFiniteNumber(pageWidth) || pageWidth <= 0 || !isFiniteNumber(pageHeight) || pageHeight <= 0) {
        return null;
    }
    const pageX = isFiniteNumber(rawDims.pageX) ? rawDims.pageX : 0;
    const pageY = isFiniteNumber(rawDims.pageY) ? rawDims.pageY : 0;
    return {
        pageWidth,
        pageHeight,
        pageX,
        pageY,
    };
}

function formatCssPercent(value: number): string {
    const normalized = Math.abs(value) < 1e-10 ? 0 : value;
    const fixed = normalized.toFixed(4);
    return `${fixed.replace(/\.?0+$/u, '') || '0'}%`;
}

function resolveAriaRole(
    role: string,
    scope: string | null,
    hasAccessibleName: boolean,
): {
    ariaRole: string | null;
    headingLevel: number | null;
} {
    if (role.length === 0 || role === 'Root') {
        return { ariaRole: null, headingLevel: null };
    }

    const headingMatch = HEADING_ROLE_PATTERN.exec(role);
    if (headingMatch) {
        const level = Number.parseInt(headingMatch[1]!, 10);
        if (Number.isFinite(level) && level >= 1 && level <= MAX_HEADING_LEVEL) {
            return { ariaRole: 'heading', headingLevel: level };
        }
        return { ariaRole: 'heading', headingLevel: null };
    }

    switch (role) {
        case 'Document':
        case 'DocumentFragment':
            return { ariaRole: 'document', headingLevel: null };
        case 'Part':
        case 'Index':
            return { ariaRole: 'group', headingLevel: null };
        case 'Art':
            return { ariaRole: 'article', headingLevel: null };
        case 'Sect':
            return { ariaRole: hasAccessibleName ? 'region' : 'group', headingLevel: null };
        case 'Aside':
            return { ariaRole: 'complementary', headingLevel: null };
        case 'BlockQuote':
            return { ariaRole: 'blockquote', headingLevel: null };
        case 'Caption':
            return { ariaRole: 'caption', headingLevel: null };
        case 'TOC':
        case 'L':
            return { ariaRole: 'list', headingLevel: null };
        case 'TOCI':
        case 'LI':
            return { ariaRole: 'listitem', headingLevel: null };
        case 'Title':
            return { ariaRole: 'heading', headingLevel: 1 };
        case 'P':
            return { ariaRole: 'paragraph', headingLevel: null };
        case 'H':
            return { ariaRole: 'heading', headingLevel: null };
        case 'Table':
            return { ariaRole: 'table', headingLevel: null };
        case 'THead':
        case 'TBody':
        case 'TFoot':
            return { ariaRole: 'rowgroup', headingLevel: null };
        case 'TR':
            return { ariaRole: 'row', headingLevel: null };
        case 'TH': {
            const normalizedScope = scope?.trim().toLowerCase();
            return {
                ariaRole: normalizedScope === 'row' ? 'rowheader' : 'columnheader',
                headingLevel: null,
            };
        }
        case 'TD':
            return { ariaRole: 'cell', headingLevel: null };
        case 'Note':
        case 'FENote':
            return { ariaRole: 'note', headingLevel: null };
        case 'Code':
            return { ariaRole: 'code', headingLevel: null };
        case 'Em':
            return { ariaRole: 'emphasis', headingLevel: null };
        case 'Strong':
            return { ariaRole: 'strong', headingLevel: null };
        case 'Sub':
            return { ariaRole: 'subscript', headingLevel: null };
        case 'Link':
            return { ariaRole: 'link', headingLevel: null };
        case 'Figure':
            return { ariaRole: 'figure', headingLevel: null };
        case 'Formula':
            return { ariaRole: 'math', headingLevel: null };
        case 'Form':
            return { ariaRole: hasAccessibleName ? 'form' : 'group', headingLevel: null };
        default:
            return { ariaRole: null, headingLevel: null };
    }
}

function isStructureLeaf(candidate: Record<string, unknown>): boolean {
    return typeof candidate.type === 'string' && typeof candidate.role !== 'string' && !Array.isArray(candidate.children);
}

function hasEnclosingLinkFrame(frame: IBuildFrame | null): boolean {
    let cursor = frame;
    while (cursor !== null) {
        if (cursor.isLink) {
            return true;
        }
        cursor = cursor.parentFrame;
    }
    return false;
}

function createBuildFrame(node: Record<string, unknown>, depth: number, parentFrame: IBuildFrame | null, isRoot: boolean): IBuildFrame {
    const rawRole = typeof node.role === 'string' ? node.role.trim() : '';
    const alt = normalizeTextValue(node.alt);
    const actualText = normalizeTextValue(node.actualText);
    const lang = normalizeLangValue(node.lang);
    const summary = normalizeTextValue(node.summary);
    const short = normalizeTextValue(node.short);
    const structId = typeof node.structId === 'string' && node.structId.trim().length > 0 ? node.structId : null;
    const scope = typeof node.scope === 'string' ? node.scope : null;
    const { ariaRole, headingLevel } = isRoot
        ? { ariaRole: null, headingLevel: null }
        : resolveAriaRole(rawRole, scope, Boolean(alt ?? actualText));
    const isTableCell = rawRole === 'TH' || rawRole === 'TD';
    const childItems = Array.isArray(node.children) ? node.children : [];

    return {
        node,
        depth,
        parentFrame,
        role: rawRole,
        ariaRole,
        headingLevel,
        alt,
        actualText,
        lang,
        summary: rawRole === 'Table' ? summary : null,
        short: rawRole === 'TH' ? short : null,
        structId,
        rowSpan: isTableCell ? normalizeSpanCount(node.rowSpan) : null,
        colSpan: isTableCell ? normalizeSpanCount(node.colSpan) : null,
        headers: isTableCell ? normalizeHeaders(node.headers) : null,
        bbox: normalizeBbox(node.bbox),
        isRoot,
        isLink: !isRoot && rawRole === 'Link',
        isFigure: !isRoot && rawRole === 'Figure',
        isWrapperForLink: !isRoot && (rawRole === 'Annot' || rawRole === 'Span' || rawRole === 'NonStruct' || rawRole === ''),
        childItems,
        childIndex: 0,
        builtParts: [],
        hasSemanticContent: false,
    };
}

/**
 * Standalone accessible PDF structure tree DOM layer built from `IPdfPage.getStructTree()`.
 *
 * Maps PDF 1.7 / PDF 2.0 structure elements to WAI-ARIA roles, preserves tagged reading
 * order via `aria-owns`, supports table header/span attributes, figure bounding-box
 * image overlays in the text layer, and transfers `Link` ARIA ownership onto eligible
 * native annotation anchors.
 */
export function createPdfStructTreeLayer(options: ICreatePdfStructTreeLayerOptions): IPdfStructTreeLayer {
    const { page } = options;
    const dims = resolveRawDims(options.rawDims);
    const identityScope =
        typeof options.identityScope === 'string' && options.identityScope.trim().length > 0
            ? options.identityScope.trim()
            : allocatePdfPageIdentityScope();

    let domIdSeq = 0;
    let renderPromise: Promise<HTMLElement | null> | null = null;
    let builtRootElement: HTMLElement | null = null;
    const annotationRecords = new Map<string, IAnnotationAriaRecord>();
    const linkOwnershipStates: ILinkOwnershipState[] = [];
    const contentOwnershipBindings: IContentOwnershipBinding[] = [];
    const figureTextLayerBoxes: IFigureTextLayerBox[] = [];
    const boundOwnedTargets = new Set<HTMLElement>();

    function allocateDomId(): string {
        domIdSeq += 1;
        return formatPdfStructNodeDomId(identityScope, domIdSeq);
    }

    function hasResolvableContent(element: HTMLElement): boolean {
        if (element.hasAttribute('aria-owns') || element.hasAttribute('aria-label') || element.hasAttribute('role')) {
            return true;
        }
        return element.querySelector('[aria-owns], [aria-label], [role]') !== null;
    }

    function restoreLinkOwnerElement(linkState: ILinkOwnershipState): void {
        const hasFallbackMeaning =
            linkState.alt !== null || linkState.ownedCandidates.some((candidate) => hasResolvableContent(candidate.element));
        if (hasFallbackMeaning) {
            linkState.ownerElement.setAttribute('role', 'link');
            if (linkState.alt !== null) {
                linkState.ownerElement.setAttribute('aria-label', linkState.alt);
            }
        } else {
            linkState.ownerElement.removeAttribute('role');
            linkState.ownerElement.removeAttribute('aria-label');
        }
    }

    function clearBoundOwnedTargets(): void {
        for (const target of boundOwnedTargets) {
            target.removeAttribute('aria-owns');
        }
        boundOwnedTargets.clear();
    }

    function lookupAnnotationRecord(annotationId: string): IAnnotationAriaRecord | null {
        const direct = annotationRecords.get(annotationId);
        if (direct) {
            return direct;
        }
        if (annotationId.startsWith(PDF_ANNOTATION_ELEMENT_ID_PREFIX)) {
            const stripped = normalizeLegacyAnnotationLeafId(annotationId);
            if (stripped) {
                return annotationRecords.get(stripped) ?? null;
            }
        }
        for (const record of annotationRecords.values()) {
            if (record.scopedDomId === annotationId) {
                return record;
            }
        }
        return null;
    }

    function buildStructureDom(rawTree: unknown): HTMLElement | null {
        if (typeof document === 'undefined' || !isRecord(rawTree)) {
            return null;
        }

        const rawRootRole = typeof rawTree.role === 'string' ? rawTree.role.trim() : '';
        const normalizedRoot: Record<string, unknown> =
            rawRootRole === 'Root'
                ? rawTree
                : {
                      role: 'Root',
                      children: [rawTree],
                  };

        const claimedContentIds = new Set<string>();
        const claimedAnnotationIds = new Set<string>();
        const structIdToDomId = new Map<string, string>();
        const pendingHeaderRefs: IPendingHeaderRef[] = [];
        const activeAncestors = new Set<object>();

        let visitedNodes = 1;
        let rootElement: HTMLSpanElement | null = null;

        const rootFrame = createBuildFrame(normalizedRoot, 0, null, true);
        activeAncestors.add(normalizedRoot);
        const stack: IBuildFrame[] = [rootFrame];

        while (stack.length > 0) {
            const frame = stack[stack.length - 1]!;

            if (frame.childIndex < frame.childItems.length) {
                const rawChild = frame.childItems[frame.childIndex];
                frame.childIndex += 1;

                if (!isRecord(rawChild)) {
                    continue;
                }

                if (isStructureLeaf(rawChild)) {
                    const leafType = rawChild.type as string;
                    const leafId = normalizeIdRef(rawChild.id);
                    if (!leafId) {
                        continue;
                    }
                    if (leafType === 'content') {
                        if (!claimedContentIds.has(leafId)) {
                            claimedContentIds.add(leafId);
                            frame.builtParts.push({
                                kind: 'content',
                                id: leafId,
                                domId: formatPdfMarkedContentDomId(identityScope, leafId),
                            });
                            frame.hasSemanticContent = true;
                        }
                    } else if (leafType === 'annotation') {
                        const logicalAnnotationId = normalizeLegacyAnnotationLeafId(leafId);
                        if (logicalAnnotationId && !claimedAnnotationIds.has(logicalAnnotationId)) {
                            claimedAnnotationIds.add(logicalAnnotationId);
                            frame.builtParts.push({
                                kind: 'annotation',
                                id: logicalAnnotationId,
                                domId: formatPdfAnnotationDomId(identityScope, logicalAnnotationId),
                            });
                            frame.hasSemanticContent = true;
                        }
                    }
                    continue;
                }

                const childRole = typeof rawChild.role === 'string' ? rawChild.role.trim() : '';
                if (childRole === 'Artifact') {
                    continue;
                }
                if (frame.depth + 1 > MAX_STRUCT_TREE_DEPTH || visitedNodes >= MAX_STRUCT_TREE_NODES || activeAncestors.has(rawChild)) {
                    continue;
                }

                visitedNodes += 1;
                activeAncestors.add(rawChild);
                stack.push(createBuildFrame(rawChild, frame.depth + 1, frame, false));
                continue;
            }

            stack.pop();
            activeAncestors.delete(frame.node);

            const label = frame.alt ?? frame.actualText;
            const hasOwnMeaning = label !== null || frame.summary !== null || frame.bbox !== null;
            if (!frame.hasSemanticContent && !hasOwnMeaning) {
                continue;
            }

            const element = document.createElement('span');
            if (frame.isRoot) {
                element.className = 'structTree';
            } else if (frame.ariaRole) {
                element.setAttribute('role', frame.ariaRole);
            }

            if (frame.headingLevel !== null) {
                element.setAttribute('aria-level', String(frame.headingLevel));
            }
            if (frame.lang !== null) {
                element.setAttribute('lang', frame.lang);
            }
            if (label !== null) {
                element.setAttribute('aria-label', label);
            }
            if (frame.rowSpan !== null) {
                element.setAttribute('aria-rowspan', String(frame.rowSpan));
            }
            if (frame.colSpan !== null) {
                element.setAttribute('aria-colspan', String(frame.colSpan));
            }
            if (frame.summary !== null) {
                element.setAttribute('aria-description', frame.summary);
            } else if (frame.short !== null && label === null) {
                element.setAttribute('aria-description', frame.short);
            }
            if (frame.structId !== null && !structIdToDomId.has(frame.structId)) {
                const domId = allocateDomId();
                element.id = domId;
                structIdToDomId.set(frame.structId, domId);
            }
            if (frame.headers !== null) {
                pendingHeaderRefs.push({
                    element,
                    headers: frame.headers,
                });
            }

            let firstContentId: string | null = null;
            const allPartsAreContent = frame.builtParts.length > 0 && frame.builtParts.every((part) => part.kind === 'content');
            const frameAnnotations: IAnnotationLeafRef[] = [];
            const linkOwnedCandidates: ILinkOwnedCandidate[] = [];

            if (!frame.isRoot && !frame.isLink && allPartsAreContent) {
                const contentDomIds: string[] = [];
                for (const part of frame.builtParts) {
                    if (part.kind === 'content') {
                        contentDomIds.push(part.domId);
                        firstContentId ??= part.id;
                    }
                }
                element.setAttribute('aria-owns', contentDomIds.join(' '));
                contentOwnershipBindings.push({
                    element,
                    domIds: contentDomIds,
                });
            } else {
                for (const part of frame.builtParts) {
                    if (part.kind === 'content') {
                        firstContentId ??= part.id;
                        const contentSpan = document.createElement('span');
                        contentSpan.setAttribute('aria-owns', part.domId);
                        contentOwnershipBindings.push({
                            element: contentSpan,
                            domIds: [part.domId],
                        });
                        if (frame.isLink) {
                            const childId = allocateDomId();
                            contentSpan.id = childId;
                            linkOwnedCandidates.push({ id: childId, element: contentSpan });
                        }
                        element.append(contentSpan);
                    } else if (part.kind === 'annotation') {
                        const annotSpan = document.createElement('span');
                        element.append(annotSpan);
                        frameAnnotations.push({
                            id: part.id,
                            domId: part.domId,
                            leafElement: annotSpan,
                            fallbackAlt: label,
                            fallbackLang: frame.lang,
                        });
                    } else {
                        firstContentId ??= part.firstContentId;
                        if (part.bubbledAnnotations.length > 0) {
                            frameAnnotations.push(...part.bubbledAnnotations);
                        }
                        if (frame.isLink) {
                            const childId = part.element.id || allocateDomId();
                            part.element.id = childId;
                            linkOwnedCandidates.push({ id: childId, element: part.element });
                        }
                        element.append(part.element);
                    }
                }
            }

            let bubbledAnnotations: IAnnotationLeafRef[] = [];
            if (frameAnnotations.length > 0) {
                if (!frame.isLink && frame.isWrapperForLink && hasEnclosingLinkFrame(frame.parentFrame)) {
                    bubbledAnnotations = frameAnnotations.map((entry) => ({
                        id: entry.id,
                        domId: entry.domId,
                        leafElement: entry.leafElement,
                        fallbackAlt: label ?? entry.fallbackAlt,
                        fallbackLang: frame.lang ?? entry.fallbackLang,
                    }));
                } else {
                    const linkOwnershipState: ILinkOwnershipState | null = frame.isLink
                        ? {
                              activeOwnerAnnotationId: null,
                              ownerElement: element,
                              alt: label,
                              ownedCandidates: linkOwnedCandidates,
                          }
                        : null;
                    if (linkOwnershipState) {
                        linkOwnershipStates.push(linkOwnershipState);
                    }
                    for (const entry of frameAnnotations) {
                        const ownedCandidates: ILinkOwnedCandidate[] = [];
                        if (frame.isLink) {
                            for (const candidate of linkOwnedCandidates) {
                                if (!candidate.element.contains(entry.leafElement)) {
                                    ownedCandidates.push(candidate);
                                }
                            }
                        }
                        annotationRecords.set(entry.id, {
                            logicalId: entry.id,
                            scopedDomId: entry.domId,
                            leafElement: entry.leafElement,
                            ownerElement: element,
                            isLink: frame.isLink,
                            alt: label ?? entry.fallbackAlt,
                            lang: frame.lang ?? entry.fallbackLang,
                            ownedCandidates,
                            linkOwnershipState,
                        });
                    }
                }
            }

            if (frame.bbox !== null && firstContentId !== null && (frame.isFigure || frame.ariaRole === 'math' || label !== null)) {
                figureTextLayerBoxes.push({
                    mcid: firstContentId,
                    bbox: frame.bbox,
                    alt: label,
                    lang: frame.lang,
                });
            }

            if (frame.parentFrame) {
                frame.parentFrame.builtParts.push({
                    kind: 'element',
                    element,
                    firstContentId,
                    bubbledAnnotations,
                });
                frame.parentFrame.hasSemanticContent = true;
            } else {
                rootElement = element;
            }
        }

        for (const pending of pendingHeaderRefs) {
            const resolvedIds: string[] = [];
            const seen = new Set<string>();
            for (const headerStructId of pending.headers) {
                const domId = structIdToDomId.get(headerStructId);
                if (!domId || domId === pending.element.id || seen.has(domId)) {
                    continue;
                }
                seen.add(domId);
                resolvedIds.push(domId);
            }
            if (resolvedIds.length > 0) {
                pending.element.setAttribute('aria-describedby', resolvedIds.join(' '));
            }
        }

        builtRootElement = rootElement;
        return rootElement;
    }

    function render(): Promise<HTMLElement | null> {
        if (renderPromise) {
            return renderPromise;
        }
        if (typeof page.getStructTree !== 'function') {
            renderPromise = Promise.resolve(null);
            return renderPromise;
        }
        renderPromise = Promise.resolve(page.getStructTree()).then((tree) => buildStructureDom(tree));
        return renderPromise;
    }

    function updateTextLayer(textLayer: HTMLElement): void {
        if (typeof document === 'undefined') {
            return;
        }
        // A page can be staged off-DOM, or open in two views with equal MCIDs.
        const marked = new Map<string, HTMLElement>();
        for (const item of textLayer.querySelectorAll<HTMLElement>('.markedContent[id]')) {
            if (item.hidden || item.style.visibility === 'hidden') {
                continue;
            }
            if (!marked.has(item.id)) {
                marked.set(item.id, item);
            }
        }

        for (const binding of contentOwnershipBindings) {
            const presentDomIds = binding.domIds.filter((domId) => marked.has(domId));
            if (presentDomIds.length > 0) {
                binding.element.setAttribute('aria-owns', presentDomIds.join(' '));
            } else {
                binding.element.removeAttribute('aria-owns');
            }
        }

        if (!dims || figureTextLayerBoxes.length === 0) {
            return;
        }
        for (const box of figureTextLayerBoxes) {
            const target = marked.get(formatPdfMarkedContentDomId(identityScope, box.mcid));
            if (!target) {
                continue;
            }
            if (target.querySelector('span[data-struct-figure-box="true"]')) {
                continue;
            }

            const [x1, y1, x2, y2] = box.bbox;
            const xMin = Math.min(x1, x2);
            const xMax = Math.max(x1, x2);
            const yMin = Math.min(y1, y2);
            const yMax = Math.max(y1, y2);

            const leftPct = ((xMin - dims.pageX) / dims.pageWidth) * 100;
            const topPct = ((dims.pageY + dims.pageHeight - yMax) / dims.pageHeight) * 100;
            const widthPct = ((xMax - xMin) / dims.pageWidth) * 100;
            const heightPct = ((yMax - yMin) / dims.pageHeight) * 100;

            const imgSpan = document.createElement('span');
            imgSpan.setAttribute('role', 'img');
            imgSpan.dataset.structFigureBox = 'true';
            if (box.alt !== null) {
                imgSpan.setAttribute('aria-label', box.alt);
            }
            if (box.lang !== null) {
                imgSpan.setAttribute('lang', box.lang);
            }
            imgSpan.style.position = 'absolute';
            imgSpan.style.left = formatCssPercent(leftPct);
            imgSpan.style.top = formatCssPercent(topPct);
            imgSpan.style.width = formatCssPercent(widthPct);
            imgSpan.style.height = formatCssPercent(heightPct);
            target.append(imgSpan);
        }
    }

    function reconcileAnnotationsSync(annotationLayer: HTMLElement | null, reconcileOptions?: IPdfStructTreeReconcileOptions): void {
        clearBoundOwnedTargets();
        for (const linkState of linkOwnershipStates) {
            linkState.activeOwnerAnnotationId = null;
        }

        if (!annotationLayer || !builtRootElement) {
            for (const record of annotationRecords.values()) {
                record.leafElement.removeAttribute('aria-owns');
            }
            for (const linkState of linkOwnershipStates) {
                restoreLinkOwnerElement(linkState);
            }
            return;
        }

        const mountedByLogicalId = new Map<string, HTMLElement>();
        for (const candidate of annotationLayer.querySelectorAll<HTMLElement>('[data-element-id][id]')) {
            const logicalId = candidate.dataset.elementId;
            if (!logicalId || mountedByLogicalId.has(logicalId)) {
                continue;
            }
            if (candidate.id !== formatPdfAnnotationDomId(identityScope, logicalId)) {
                continue;
            }
            if (candidate.hidden || candidate.style.visibility === 'hidden') {
                continue;
            }
            const section = candidate.closest<HTMLElement>('section');
            if (section && (section.hidden || section.style.visibility === 'hidden')) {
                continue;
            }
            mountedByLogicalId.set(logicalId, candidate);
        }

        for (const record of annotationRecords.values()) {
            const target = mountedByLogicalId.get(record.logicalId) ?? null;
            if (!target) {
                record.leafElement.removeAttribute('aria-owns');
                continue;
            }
            const createsCycle =
                target === record.leafElement || target.contains(record.leafElement) || record.leafElement.contains(target);
            if (createsCycle) {
                record.leafElement.removeAttribute('aria-owns');
                continue;
            }

            if (record.isLink && record.linkOwnershipState) {
                const isEligibleAnchor =
                    target.localName === 'a' &&
                    (reconcileOptions?.isLinkEligible ? reconcileOptions.isLinkEligible(target as HTMLAnchorElement) : true);
                if (!isEligibleAnchor) {
                    record.leafElement.removeAttribute('aria-owns');
                    continue;
                }
                record.leafElement.setAttribute('aria-owns', target.id);
                if (record.alt !== null && record.alt.trim().length > 0) {
                    target.setAttribute('aria-label', record.alt);
                }
                if (record.lang !== null) {
                    target.setAttribute('lang', record.lang);
                }
                if (record.linkOwnershipState.activeOwnerAnnotationId === null) {
                    record.linkOwnershipState.activeOwnerAnnotationId = record.logicalId;
                    const ownedIds = record.ownedCandidates
                        .filter(
                            (candidate) =>
                                candidate.element !== target &&
                                !candidate.element.contains(target) &&
                                !target.contains(candidate.element) &&
                                !candidate.element.contains(record.leafElement) &&
                                builtRootElement?.contains(candidate.element) === true &&
                                hasResolvableContent(candidate.element),
                        )
                        .map((candidate) => candidate.id);
                    if (ownedIds.length > 0) {
                        target.setAttribute('aria-owns', ownedIds.join(' '));
                        boundOwnedTargets.add(target);
                    }
                }
                continue;
            }

            record.leafElement.setAttribute('aria-owns', target.id);
            const hasExistingName =
                (target.getAttribute('aria-label')?.trim().length ?? 0) > 0 ||
                (target.getAttribute('aria-labelledby')?.trim().length ?? 0) > 0;
            if (record.alt !== null && record.alt.trim().length > 0 && !hasExistingName) {
                target.setAttribute('aria-label', record.alt);
            }
            if (record.lang !== null && !target.hasAttribute('lang')) {
                target.setAttribute('lang', record.lang);
            }
        }

        for (const linkState of linkOwnershipStates) {
            if (linkState.activeOwnerAnnotationId !== null) {
                linkState.ownerElement.removeAttribute('role');
                linkState.ownerElement.removeAttribute('aria-label');
            } else {
                restoreLinkOwnerElement(linkState);
            }
        }
    }

    async function reconcileAnnotations(
        annotationLayer: HTMLElement | null,
        reconcileOptions?: IPdfStructTreeReconcileOptions,
    ): Promise<void> {
        if (!builtRootElement) {
            try {
                const rendered = await render();
                if (!rendered) {
                    return;
                }
            } catch {
                return;
            }
        }
        reconcileAnnotationsSync(annotationLayer, reconcileOptions);
    }

    function clearAnnotationOwnership(): void {
        reconcileAnnotationsSync(null);
    }

    async function getAriaAttributes(annotationId: string, ariaOptions?: IPdfStructTreeAriaOptions): Promise<Map<string, string> | null> {
        const normalizedId = normalizeIdRef(annotationId);
        if (!normalizedId) {
            return null;
        }
        try {
            const rendered = await render();
            if (!rendered) {
                return null;
            }
        } catch {
            return null;
        }

        const record = lookupAnnotationRecord(normalizedId);
        if (!record) {
            return null;
        }

        const attributes = new Map<string, string>();
        const enableLinkOwnership = ariaOptions?.enableLinkOwnership === true;

        if (record.isLink && record.linkOwnershipState) {
            if (enableLinkOwnership) {
                record.leafElement.setAttribute('aria-owns', record.scopedDomId);
                record.ownerElement.removeAttribute('role');
                if (record.alt !== null) {
                    record.ownerElement.removeAttribute('aria-label');
                    attributes.set('aria-label', record.alt);
                }
                if (record.lang !== null) {
                    attributes.set('lang', record.lang);
                }
                if (
                    record.linkOwnershipState.activeOwnerAnnotationId === null ||
                    record.linkOwnershipState.activeOwnerAnnotationId === record.logicalId
                ) {
                    record.linkOwnershipState.activeOwnerAnnotationId = record.logicalId;
                    const ownedIds = record.ownedCandidates
                        .filter((candidate) => hasResolvableContent(candidate.element))
                        .map((candidate) => candidate.id);
                    if (ownedIds.length > 0) {
                        attributes.set('aria-owns', ownedIds.join(' '));
                    }
                }
            } else {
                record.leafElement.removeAttribute('aria-owns');
                if (record.linkOwnershipState.activeOwnerAnnotationId === record.logicalId) {
                    record.linkOwnershipState.activeOwnerAnnotationId = null;
                    restoreLinkOwnerElement(record.linkOwnershipState);
                }
                if (record.alt !== null) {
                    attributes.set('aria-label', record.alt);
                }
                if (record.lang !== null) {
                    attributes.set('lang', record.lang);
                }
            }
        } else {
            if (record.alt !== null) {
                attributes.set('aria-label', record.alt);
            }
            if (record.lang !== null) {
                attributes.set('lang', record.lang);
            }
        }

        return attributes.size > 0 ? attributes : null;
    }

    return {
        identityScope,
        render,
        updateTextLayer,
        reconcileAnnotations,
        clearAnnotationOwnership,
        getAriaAttributes,
    };
}
