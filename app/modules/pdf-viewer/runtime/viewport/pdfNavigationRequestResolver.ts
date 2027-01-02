import type { IPdfDocument } from '@app/types/pdfDocument';
import type { TPdfViewRotation } from '@contracts/shared';
import { clamp } from 'es-toolkit/math';
import type { IAnnotationMarkerRect } from '@app/types/annotations';
import type { IPdfSemanticAnchor, IPdfViewportGeometry } from '@app/modules/document-viewer/public';
import type { IDocumentNavigationRequest, TDocumentNavigationTarget } from '@app/modules/document-viewer/public/navigation';
import {
    assembleTextLayerSearchText,
    createTextLayerRangesForSearchMatch,
    createTextLayerRangesForSearchMatchFromIndex,
    getCachedTextLayerIndex,
    type ITextLayerSearchMatchRanges,
} from '@app/modules/pdf-viewer/engine/search/pdfSearchHighlightDom';
import { resolveSearchTargetRangeInAssembledLayer } from '@app/modules/pdf-viewer/engine/search/buildVisualMatchesWithCurrent';
import { isAbortError } from '@contracts/isAbortError';
import { normalizeSearchText } from '@pdf-core';
import { resolveBookmarkDestinationTarget } from '@app/utils/pdfOutlineHelpers';

export interface IResolvedPdfNavigationTarget {
    page: number;
    rect: IAnnotationMarkerRect | null;
    alignHorizontal?: 'start' | 'center' | undefined;
}

interface IClientRectBox {
    left: number;
    top: number;
    right: number;
    bottom: number;
    width: number;
    height: number;
}

function normalizeComparableSearchText(value: string, matchCase: boolean) {
    const normalized = normalizeSearchText(value).replace(/\p{White_Space}+/gu, ' ');
    return matchCase ? normalized : normalized.toLocaleLowerCase();
}

function matchedTextMatchesSearchTarget(matchedText: string, targetText: string, matchCase: boolean) {
    return normalizeComparableSearchText(matchedText, matchCase) === normalizeComparableSearchText(targetText, matchCase);
}

function toClientRectBox(rect: DOMRect): IClientRectBox {
    const right = typeof rect.right === 'number' ? rect.right : rect.left + rect.width;
    const bottom = typeof rect.bottom === 'number' ? rect.bottom : rect.top + rect.height;
    return {
        left: rect.left,
        top: rect.top,
        right,
        bottom,
        width: right - rect.left,
        height: bottom - rect.top,
    };
}

function unionClientRectBoxes(first: IClientRectBox, second: IClientRectBox): IClientRectBox {
    const left = Math.min(first.left, second.left);
    const top = Math.min(first.top, second.top);
    const right = Math.max(first.right, second.right);
    const bottom = Math.max(first.bottom, second.bottom);
    return {
        left,
        top,
        right,
        bottom,
        width: right - left,
        height: bottom - top,
    };
}

function collectRangesClientRectBox(ranges: readonly Range[], container: HTMLElement): IClientRectBox | null {
    const rawBoxes: IClientRectBox[] = [];
    for (const range of ranges) {
        const clientRects = Array.from(range.getClientRects?.() ?? []);
        if (clientRects.length > 0) {
            for (const clientRect of clientRects) {
                rawBoxes.push(toClientRectBox(clientRect));
            }
            continue;
        }
        const bounding = range.getBoundingClientRect?.();
        if (bounding) {
            rawBoxes.push(toClientRectBox(bounding));
        }
    }
    const positiveArea = rawBoxes.filter((box) => box.width > 0 && box.height > 0);
    const boxes = positiveArea.length > 0 ? positiveArea : rawBoxes.filter((box) => box.width > 0 || box.height > 0);
    const first = boxes[0];
    if (!first) {
        return null;
    }

    // Frame the full multi-span match when it fits the viewport; when zoomed in
    // tighter than a wrapped match's span across margins, center on its start.
    let selected = first;
    for (let index = 1; index < boxes.length; index += 1) {
        const candidate = unionClientRectBoxes(selected, boxes[index]!);
        const fitsWidth = container.clientWidth <= 0 || candidate.width <= container.clientWidth;
        const fitsHeight = container.clientHeight <= 0 || candidate.height <= container.clientHeight;
        if (!fitsWidth || !fitsHeight) {
            break;
        }
        selected = candidate;
    }
    return selected;
}

function normalizedPointRect(top: number, left = 0.5): IAnnotationMarkerRect {
    return {
        left: clamp(left, 0, 1),
        top: clamp(top, 0, 1),
        width: 0,
        height: 0,
    };
}

function rotateBookmarkPointTarget(
    page: number,
    rect: IAnnotationMarkerRect,
    viewRotation: TPdfViewRotation,
): IResolvedPdfNavigationTarget {
    if (viewRotation === 0 || rect.width !== 0 || rect.height !== 0 || rect.top <= 0) {
        return { page, rect };
    }
    return viewRotation === 180
        ? { page, rect: normalizedPointRect(1 - rect.top) }
        : { page, rect: normalizedPointRect(0, viewRotation === 90 ? 1 - rect.top : rect.top), alignHorizontal: 'start' };
}

export async function resolvePdfNavigationTarget(
    target: TDocumentNavigationTarget,
    pdfDocument: IPdfDocument | null,
    signal?: AbortSignal,
    viewRotation: TPdfViewRotation = 0,
    source?: IDocumentNavigationRequest['source'],
): Promise<IResolvedPdfNavigationTarget> {
    if (signal?.aborted) {
        throw new DOMException('PDF navigation was superseded', 'AbortError');
    }
    if (target.kind === 'page') {
        return {
            page: target.page,
            rect: null,
        };
    }
    if (target.kind === 'rect') {
        return source === 'bookmark'
            ? rotateBookmarkPointTarget(target.page, target.rect, viewRotation)
            : { page: target.page, rect: target.rect };
    }
    if (target.kind === 'text-anchor') {
        return {
            page: target.page,
            rect: null,
        };
    }
    if (!pdfDocument) {
        throw new DOMException('Named destination requires a PDF document', 'AbortError');
    }
    const destination = await resolveBookmarkDestinationTarget(pdfDocument, target.destination, signal, viewRotation);
    if (signal?.aborted) {
        throw new DOMException('PDF navigation was superseded', 'AbortError');
    }
    if (!destination) {
        throw new DOMException('Named destination could not be resolved', 'AbortError');
    }
    const hasX = typeof destination.pageXRatio === 'number';
    const hasY = typeof destination.pageYRatio === 'number';
    return {
        page: destination.page,
        rect: hasX || hasY ? normalizedPointRect(destination.pageYRatio ?? 0, destination.pageXRatio ?? 0.5) : null,
        ...(hasX ? { alignHorizontal: destination.centerX ? 'center' : 'start' } : {}),
    };
}

export function resolvePdfNavigationAnchor(
    request: IDocumentNavigationRequest,
    target: IResolvedPdfNavigationTarget,
    geometry?: IPdfViewportGeometry | null,
): IPdfSemanticAnchor {
    if (request.target.kind === 'page' && request.target.anchor?.page === target.page) {
        return request.target.anchor;
    }
    const rect = target.rect;
    if (request.alignment === 'rect-center' && rect) {
        const pageHeight = geometry?.pageRects[target.page - 1]?.height ?? 0;
        const revealStart = request.source === 'annotation' && geometry && rect.height * pageHeight > geometry.viewportHeight;
        return {
            page: target.page,
            pageXFraction: clamp(rect.left + rect.width / 2, 0, 1),
            pageYFraction: clamp(rect.top + (revealStart ? 0 : rect.height / 2), 0, 1),
            viewportXFraction: 0.5,
            viewportYFraction: revealStart ? 0 : 0.5,
            affinity: revealStart ? 'start' : 'center',
        };
    }
    // A page that fits the viewport keeps its top in view.
    const pageRect = geometry?.pageRects[target.page - 1];
    if (request.alignment === 'page-bottom' && pageRect && geometry && pageRect.height > geometry.viewportHeight) {
        return {
            page: target.page,
            pageXFraction: 0.5,
            pageYFraction: 1,
            viewportXFraction: 0.5,
            viewportYFraction: 1,
            affinity: 'end',
        };
    }
    const alignHorizontal =
        target.alignHorizontal && (!pageRect || !geometry || pageRect.width > geometry.viewportWidth) ? target.alignHorizontal : undefined;
    return {
        page: target.page,
        pageXFraction: rect && alignHorizontal ? clamp(rect.left, 0, 1) : 0.5,
        pageYFraction: rect ? clamp(rect.top, 0, 1) : 0,
        viewportXFraction: alignHorizontal === 'start' ? 0 : 0.5,
        viewportYFraction: 0,
        affinity: 'start',
    };
}

export async function resolveTextAnchorRect(
    container: HTMLElement,
    target: Extract<TDocumentNavigationTarget, { kind: 'text-anchor' }>,
    signal?: AbortSignal,
): Promise<IAnnotationMarkerRect | null> {
    const page = container.querySelector<HTMLElement>(`.page_container[data-page="${target.page}"]`);
    const textLayer = page?.querySelector<HTMLElement>('.text-layer');
    if (!page || !textLayer) {
        return null;
    }
    const spans = Array.from(textLayer.querySelectorAll<HTMLElement>('span'));
    if (target.searchRange) {
        const matchCase = target.searchOptions?.matchCase ?? false;
        const exactMatch = createTextLayerRangesForSearchMatch(textLayer, target.searchRange);
        const exactValid = exactMatch && matchedTextMatchesSearchTarget(exactMatch.matchedText, target.text, matchCase) ? exactMatch : null;
        const canReconcileInWorker = Boolean(target.searchQuery || Number.isSafeInteger(target.pageMatchIndex));
        // A multi-hit page's canonical range may drift onto an earlier identical hit;
        // reconcile through the worker match owner whenever duplicates are possible or exact mapping misses.
        const preferWorker =
            canReconcileInWorker &&
            (!exactValid ||
                (Number.isSafeInteger(target.pageMatchIndex) &&
                    (target.expectedPageMatchCount === undefined || target.expectedPageMatchCount > 1)));
        let match: ITextLayerSearchMatchRanges | null = preferWorker ? null : exactValid;
        if (preferWorker) {
            try {
                const index = getCachedTextLayerIndex(textLayer);
                const reconciled = await resolveSearchTargetRangeInAssembledLayer(assembleTextLayerSearchText(index), target, signal);
                const candidate = reconciled
                    ? createTextLayerRangesForSearchMatchFromIndex(index, reconciled.assembled, reconciled.range)
                    : null;
                if (candidate && matchedTextMatchesSearchTarget(candidate.matchedText, target.text, matchCase)) {
                    match = candidate;
                }
            } catch (error) {
                if (isAbortError(error)) {
                    throw error;
                }
            }
            match ??= exactValid;
        }
        const rect = match ? collectRangesClientRectBox(match.ranges, container) : null;
        if (rect && (rect.width > 0 || rect.height > 0)) {
            const pageRect = page.getBoundingClientRect();
            if (pageRect.width > 0 && pageRect.height > 0) {
                return {
                    left: clamp((rect.left - pageRect.left) / pageRect.width, 0, 1),
                    top: clamp((rect.top - pageRect.top) / pageRect.height, 0, 1),
                    width: clamp(rect.width / pageRect.width, 0, 1),
                    height: clamp(rect.height / pageRect.height, 0, 1),
                };
            }
        }
        // A canonical range and page-local occurrence are the only reliable
        // identities for a search result. If neither maps, keep page-level
        // navigation rather than jumping to the first duplicate span.
        return null;
    }
    const needle = `${target.prefix ?? ''}${target.text}${target.suffix ?? ''}`.normalize('NFKC');
    const matchingSpan = spans.find((span) => {
        const value = span.textContent.normalize('NFKC');
        return value.includes(needle) || value.includes(target.text.normalize('NFKC'));
    });
    if (!matchingSpan) {
        return null;
    }
    const pageRect = page.getBoundingClientRect();
    const rect = matchingSpan.getBoundingClientRect();
    if (pageRect.width <= 0 || pageRect.height <= 0) {
        return null;
    }
    return {
        left: clamp((rect.left - pageRect.left) / pageRect.width, 0, 1),
        top: clamp((rect.top - pageRect.top) / pageRect.height, 0, 1),
        width: clamp(rect.width / pageRect.width, 0, 1),
        height: clamp(rect.height / pageRect.height, 0, 1),
    };
}

export function isPdfNavigationReady(
    container: HTMLElement,
    page: number,
    readiness: IDocumentNavigationRequest['readiness'],
    isCanvasFresh: (page: number) => boolean,
) {
    if (readiness === 'metrics') {
        return true;
    }
    if (!isCanvasFresh(page)) {
        return false;
    }
    if (readiness === 'page-canvas') {
        return true;
    }
    const pageElement = container.querySelector<HTMLElement>(`.page_container[data-page="${page}"]`);
    if (readiness === 'text-layer') {
        const textLayer = pageElement?.querySelector<HTMLElement>('.text-layer');
        return textLayer?.dataset.pdfTextLayerReady === 'true';
    }
    return Boolean(pageElement?.querySelector('.pdf-annotation-editor-layer'));
}
