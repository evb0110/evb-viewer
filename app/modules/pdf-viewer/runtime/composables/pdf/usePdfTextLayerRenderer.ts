import {
    ensurePdfPageIdentityScope,
    pdfViewerDomSelectors,
    registerPdfAnnotationLayerClearedListener,
} from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import { readPdfPageDocumentTeardownSignal } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentSource';
import type { IPdfDocumentPageLease, IPdfPage, IPdfTextContent, IPdfViewport } from '@app/types/pdfDocument';
import { isAbortError } from '@contracts/isAbortError';
import { pageNumberToPageIndex, requirePageNumber, type TPageIndex, type TPageNumber } from '@contracts/pageNumbers';
import type { TDocumentRef } from '@contracts/documentRef';
import { watch, type MaybeRefOrGetter } from 'vue';
import { tryOnScopeDispose } from '@vueuse/core';
import type { IPdfPageMatches, IPdfSearchMatch } from '@app/types/pdfUi';
import type { IOcrWord } from '@contracts/shared';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { buildOcrWordKey } from '@contracts/ocrText';
import { usePdfSearchHighlight } from '@app/modules/pdf-viewer/runtime/composables/usePdfSearchHighlight';
import {
    setupTextLayer,
    syncTextLayerSelectionHost,
    teardownTextLayer,
} from '@app/modules/pdf-viewer/runtime/composables/useTextLayerSelection';
import { isOcrDebugEnabled, usePdfWordBoxes } from '@app/modules/pdf-viewer/runtime/composables/usePdfWordBoxes';
import { useOcrTextContent } from '@app/modules/pdf-viewer/runtime/composables/pdf/useOcrTextContent';
import {
    pdfViewportScrollActivity,
    type IPdfViewportScrollActivity,
} from '@app/modules/pdf-viewer/runtime/composables/pdf/pdfViewportScrollActivity';
import type {
    IPageHighlightSignatureState,
    TPageMatchEntry,
    TTextLayerTextContentSource,
} from '@app/modules/pdf-viewer/runtime/composables/pdf/pdfTextLayerRendererTypes';
import { getHighlightMode } from '@app/modules/pdf-viewer/engine/search/pdfSearchHighlightCss';
import {
    clearTextLayerIndexCache,
    clearTextLayerTextMapping,
    registerTextLayerTextMapping,
} from '@app/modules/pdf-viewer/engine/search/pdfSearchHighlightDom';
import { BrowserLogger } from '@app/utils/browserLogger';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { PDF_SELECTABLE_TEXT_OPTIONS, UnsupportedPdfPageTextError, type IPdfPageTextOptions } from '@pdf-core/pdfPageText';
import { measureDevPerf } from '@app/modules/pdf-viewer/engine/devPerf';
import { logPdfNav } from '@app/modules/pdf-viewer/runtime/logPdfNav';
import { guardAsync } from '@app/utils/asyncGuard';
import { createPdfStructTreeLayer, type IPdfStructTreeLayer } from '@app/modules/pdf-viewer/runtime/rendering/createPdfStructTreeLayer';
import {
    clearPdfTextLayerTransformScale,
    createPdfTextLayer,
    type IPdfTextLayer,
} from '@app/modules/pdf-viewer/runtime/rendering/createPdfTextLayer';
import { isEligibleForStructTreeLinkOwnership } from '@app/modules/pdf-viewer/runtime/rendering/usePdfAnnotationLayerRenderer';
import { PDF_PAGE_SCALE_CSS_VARS } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';
import { coalescePdfTextLayerContent } from '@pdf-core/pdfTextItems';
import { isAutomationSession } from '@app/utils/isAutomationSession';
const HIGHLIGHT_REFRESH_BUDGET_MS = 8;
const HIGHLIGHT_REFRESH_MAX_PAGES_PER_SLICE = 4;
const PDF_TEXT_LAYER_OPTIONS = {
    ...PDF_SELECTABLE_TEXT_OPTIONS,
    includeCharMetrics: true,
} as const satisfies IPdfPageTextOptions;
/** What a text-layer element holds; `textLayer` is set once its spans are complete. */
interface IRenderedTextLayer {
    textLayer: IPdfTextLayer | null;
    structTreeDom: HTMLElement | null;
    structTreeLayer: IPdfStructTreeLayer | null;
    structTreeAbortController: AbortController | null;
    annotationClearedUnsubscribe: (() => void) | null;
    identityScope: string;
    pdfPage: IPdfPage;
    viewport: IPdfViewport;
    workingCopyPath: TDocumentRef | null;
    documentRevisionToken: TDocumentRevisionToken | null;
}

// One record per text-layer element. A rebuild replaces the record, so an
// older render of the same element knows it no longer owns it.
const renderedTextLayers = new WeakMap<HTMLElement, IRenderedTextLayer>();

const createAbortError = () => new DOMException('Text layer rendering was cancelled', 'AbortError');

function throwIfAborted(signal?: AbortSignal) {
    if (signal?.aborted) {
        throw createAbortError();
    }
}

export const usePdfTextLayerRenderer = (deps: {
    searchPageMatches: MaybeRefOrGetter<Map<number, IPdfPageMatches>>;
    currentSearchMatch: MaybeRefOrGetter<IPdfSearchMatch | null>;
    workingCopyPath: MaybeRefOrGetter<TDocumentRef | null>;
    documentRevisionToken: MaybeRefOrGetter<TDocumentRevisionToken | null>;
    viewportContainer?: MaybeRefOrGetter<HTMLElement | null> | undefined;
    leasePage?: ((pageNumber: TPageNumber) => Promise<IPdfDocumentPageLease>) | undefined;
    scrollActivity?: IPdfViewportScrollActivity | undefined;
}) => {
    const scrollActivity = deps.scrollActivity ?? pdfViewportScrollActivity;
    const activeDeferredStructTreeControllers = new Set<AbortController>();
    const deferredTextLayerWakers = new Map<number, Set<() => void>>();
    let activeBackgroundTextBuilds = 0;
    const backgroundTextBuildWaiters: Array<() => void> = [];

    function releaseBackgroundTextBuildSlot() {
        activeBackgroundTextBuilds = Math.max(0, activeBackgroundTextBuilds - 1);
        const next = backgroundTextBuildWaiters.shift();
        if (next) {
            next();
        }
    }

    function acquireBackgroundTextBuildSlot(signal?: AbortSignal): Promise<() => void> {
        throwIfAborted(signal);
        if (activeBackgroundTextBuilds === 0) {
            activeBackgroundTextBuilds = 1;
            let released = false;
            return Promise.resolve(() => {
                if (!released) {
                    released = true;
                    releaseBackgroundTextBuildSlot();
                }
            });
        }
        return new Promise<() => void>((resolve, reject) => {
            let settled = false;
            const onAbort = () => {
                if (settled) {
                    return;
                }
                settled = true;
                const index = backgroundTextBuildWaiters.indexOf(grant);
                if (index !== -1) {
                    backgroundTextBuildWaiters.splice(index, 1);
                }
                reject(createAbortError());
            };
            const grant = () => {
                if (settled) {
                    return;
                }
                settled = true;
                signal?.removeEventListener('abort', onAbort);
                if (signal?.aborted) {
                    const next = backgroundTextBuildWaiters.shift();
                    if (next) {
                        next();
                    }
                    reject(createAbortError());
                    return;
                }
                activeBackgroundTextBuilds = 1;
                let released = false;
                resolve(() => {
                    if (!released) {
                        released = true;
                        releaseBackgroundTextBuildSlot();
                    }
                });
            };
            backgroundTextBuildWaiters.push(grant);
            signal?.addEventListener('abort', onAbort, { once: true });
        });
    }
    const { clearHighlights, highlightPage } = usePdfSearchHighlight({ onCurrentMatchPainted });
    const { renderPageWordBoxes, clearWordBoxes, clearOcrDebugBoxes, renderOcrDebugBoxes } = usePdfWordBoxes();
    const { getOcrTextContent, hasPageOcrData, peekPageOcrData } = useOcrTextContent();

    const pageHighlightState: IPageHighlightSignatureState = {
        signatureByPage: new Map<number, string>(),
        pendingRoot: null,
        rafId: 0,
        continuationRafId: 0,
        refreshVersion: 0,
    };
    let hasDirtyHighlights = false;
    let paintedCurrentPage: TPageIndex | null = null;

    function isSearchHighlightActive(
        searchMatches: Map<number, IPdfPageMatches> | null | undefined,
        currentMatch: IPdfSearchMatch | null | undefined,
    ) {
        if (currentMatch) {
            return true;
        }
        if (!searchMatches || searchMatches.size === 0) {
            return false;
        }
        for (const pageMatchData of searchMatches.values()) {
            if (pageMatchData.matches.length > 0) {
                return true;
            }
        }
        return false;
    }

    function wakeDeferredTextLayer(pageNumber: number) {
        const wakers = deferredTextLayerWakers.get(pageNumber);
        if (!wakers) {
            return false;
        }
        deferredTextLayerWakers.delete(pageNumber);
        for (const wake of [...wakers]) {
            wake();
        }
        return true;
    }

    const stopCurrentSearchMatchWatch = watch(
        () => toValue(deps.currentSearchMatch)?.pageIndex ?? null,
        (pageIndex) => {
            if (pageIndex === null) {
                return;
            }
            const pageNumber = pageIndex + 1;
            if (wakeDeferredTextLayer(pageNumber)) {
                const explicitViewport = toValue(deps.viewportContainer);
                if (explicitViewport) {
                    scrollActivity.flushSettled(explicitViewport);
                }
            }
        },
        { flush: 'sync' },
    );

    tryOnScopeDispose(() => {
        stopCurrentSearchMatchWatch();
        if (pageHighlightState.rafId !== 0 && typeof window !== 'undefined') {
            window.cancelAnimationFrame(pageHighlightState.rafId);
            pageHighlightState.rafId = 0;
        }
        if (pageHighlightState.continuationRafId !== 0 && typeof window !== 'undefined') {
            window.cancelAnimationFrame(pageHighlightState.continuationRafId);
            pageHighlightState.continuationRafId = 0;
        }
        for (const controller of activeDeferredStructTreeControllers) {
            controller.abort();
        }
        activeDeferredStructTreeControllers.clear();
        deferredTextLayerWakers.clear();
        backgroundTextBuildWaiters.length = 0;
        activeBackgroundTextBuilds = 0;
        pageHighlightState.pendingRoot = null;
        pageHighlightState.signatureByPage.clear();
        hasDirtyHighlights = false;
    });

    function collectWordsFromPageMatches(pageMatchData: IPdfPageMatches) {
        const wordsByKey = new Map<string, NonNullable<NonNullable<IPdfPageMatches['matches'][number]['words']>[number]>>();

        pageMatchData.matches.forEach((match) => {
            match.words?.forEach((word) => {
                wordsByKey.set(buildOcrWordKey(word), word);
            });
        });

        return Array.from(wordsByKey.values());
    }

    function isSamePageMatchEntry(match: TPageMatchEntry, matchIndex: number, currentMatchValue: IPdfSearchMatch) {
        return (
            matchIndex === currentMatchValue.pageMatchIndex ||
            match.matchIndex === currentMatchValue.matchIndex ||
            (match.start === currentMatchValue.startOffset && match.end === currentMatchValue.endOffset)
        );
    }

    function resolveCurrentMatchWords(
        pageMatchData: IPdfPageMatches | null,
        currentMatchValue: IPdfSearchMatch | null,
        pageIndex: TPageIndex,
    ): readonly IOcrWord[] {
        if (!currentMatchValue || currentMatchValue.pageIndex !== pageIndex) {
            return [];
        }

        if (currentMatchValue.words && currentMatchValue.words.length > 0) {
            return currentMatchValue.words;
        }

        const currentPageMatch = pageMatchData?.matches.find((match, index) => isSamePageMatchEntry(match, index, currentMatchValue));

        return currentPageMatch?.words ?? [];
    }

    function hasRenderableGeometryMatch(match: TPageMatchEntry): match is TPageMatchEntry & {
        pageHeight: number;
        pageWidth: number;
        words: readonly IOcrWord[];
    } {
        return (
            Array.isArray(match.words) &&
            match.words.length > 0 &&
            typeof match.pageWidth === 'number' &&
            Number.isFinite(match.pageWidth) &&
            match.pageWidth > 0 &&
            typeof match.pageHeight === 'number' &&
            Number.isFinite(match.pageHeight) &&
            match.pageHeight > 0
        );
    }

    function hasRenderableCurrentMatchGeometry(
        currentMatchValue: IPdfSearchMatch | null,
        pageIndex: TPageIndex,
    ): currentMatchValue is IPdfSearchMatch & {
        pageWidth: number;
        pageHeight: number;
        words: readonly IOcrWord[];
    } {
        return Boolean(
            currentMatchValue &&
            currentMatchValue.pageIndex === pageIndex &&
            Array.isArray(currentMatchValue.words) &&
            currentMatchValue.words.length > 0 &&
            typeof currentMatchValue.pageWidth === 'number' &&
            Number.isFinite(currentMatchValue.pageWidth) &&
            currentMatchValue.pageWidth > 0 &&
            typeof currentMatchValue.pageHeight === 'number' &&
            Number.isFinite(currentMatchValue.pageHeight) &&
            currentMatchValue.pageHeight > 0,
        );
    }

    function computeWordsGeometryHash(words: readonly IOcrWord[] | undefined) {
        return (
            words?.reduce((hash, word) => {
                let nextHash = hash;
                nextHash = Math.imul(nextHash ^ Math.round(word.x * 100), 16777619);
                nextHash = Math.imul(nextHash ^ Math.round(word.y * 100), 16777619);
                nextHash = Math.imul(nextHash ^ Math.round(word.width * 100), 16777619);
                nextHash = Math.imul(nextHash ^ Math.round(word.height * 100), 16777619);
                return nextHash >>> 0;
            }, 2166136261) ?? 0
        );
    }

    function buildCurrentMatchSignature(currentMatchValue: IPdfSearchMatch) {
        return [
            'current',
            currentMatchValue.matchIndex,
            currentMatchValue.pageMatchIndex ?? -1,
            currentMatchValue.startOffset,
            currentMatchValue.endOffset,
            currentMatchValue.words?.length ?? 0,
            computeWordsGeometryHash(currentMatchValue.words),
        ].join(':');
    }

    function isCurrentMatchForPage(
        currentMatchValue: IPdfSearchMatch | null,
        pageIndex: TPageIndex | undefined,
    ): currentMatchValue is IPdfSearchMatch {
        return Boolean(currentMatchValue && currentMatchValue.pageIndex === pageIndex);
    }

    function buildPageHighlightSignature(pageMatchData: IPdfPageMatches | null, currentMatchValue: IPdfSearchMatch | null) {
        if (!pageMatchData || pageMatchData.matches.length === 0) {
            return isCurrentMatchForPage(currentMatchValue, pageMatchData?.pageIndex)
                ? `empty|current=${currentMatchValue.matchIndex}:${currentMatchValue.pageMatchIndex ?? -1}`
                : 'empty';
        }

        const parts: string[] = [pageMatchData.signatureToken ?? `${pageMatchData.pageIndex}:${pageMatchData.matches.length}`];

        if (isCurrentMatchForPage(currentMatchValue, pageMatchData.pageIndex)) {
            parts.push(buildCurrentMatchSignature(currentMatchValue));
        }

        return parts.join('|');
    }

    function renderWordBoxesForPageMatch(
        container: HTMLElement,
        pageMatchData: IPdfPageMatches | null,
        currentMatchValue: IPdfSearchMatch | null,
        pageIndex: TPageIndex,
        viewport?: IPdfViewport,
    ) {
        clearWordBoxes(container);

        if (!pageMatchData || pageMatchData.matches.length === 0) {
            return;
        }

        const geometryMatch = pageMatchData.matches.find(hasRenderableGeometryMatch);
        const currentGeometryMatch = hasRenderableCurrentMatchGeometry(currentMatchValue, pageIndex) ? currentMatchValue : null;
        const geometrySource = geometryMatch ?? currentGeometryMatch;
        if (!geometrySource) {
            logPdfNav(
                `[PDF-NAV] renderWordBoxesForPageMatch: page=${pageIndex + 1} no geometry source` +
                    ` pageMatches=${pageMatchData.matches.length}` +
                    ` pageWordMatches=${pageMatchData.matches.filter((match) => Array.isArray(match.words) && match.words.length > 0).length}` +
                    ` currentWords=${currentMatchValue?.words?.length ?? 0}` +
                    ` currentPage=${currentMatchValue?.pageIndex ?? 'null'}`,
            );
            return;
        }

        const wordsByKey = new Map(collectWordsFromPageMatches(pageMatchData).map((word) => [buildOcrWordKey(word), word]));
        currentGeometryMatch?.words.forEach((word) => {
            wordsByKey.set(buildOcrWordKey(word), word);
        });
        const allWords = Array.from(wordsByKey.values());
        const currentMatchWords = new Set<string>();
        resolveCurrentMatchWords(pageMatchData, currentMatchValue, pageIndex).forEach((word) => {
            currentMatchWords.add(buildOcrWordKey(word));
        });

        logPdfNav(
            `[PDF-NAV] renderWordBoxesForPageMatch: page=${pageIndex + 1}` +
                ` words=${allWords.length}` +
                ` currentWords=${currentMatchWords.size}` +
                ` source=${geometryMatch ? 'page' : 'current'}` +
                ` pageSize=${geometrySource.pageWidth.toFixed(2)}x${geometrySource.pageHeight.toFixed(2)}`,
        );

        renderPageWordBoxes(
            container,
            allWords,
            geometrySource.pageWidth,
            geometrySource.pageHeight,
            currentMatchWords.size > 0 ? currentMatchWords : undefined,
            geometrySource.rotation ?? 0,
            viewport,
        );
        if (currentMatchValue?.pageIndex === pageIndex && container.querySelector('.pdf-word-box--current')) {
            onCurrentMatchPainted(container, currentMatchValue);
        }
    }

    function hasPageMatchWordBoxes(pageMatchData: IPdfPageMatches | null) {
        return Boolean(pageMatchData?.matches.some(hasRenderableGeometryMatch));
    }

    function hasSearchGeometryForPage(
        pageMatchData: IPdfPageMatches | null,
        currentMatchValue: IPdfSearchMatch | null,
        pageIndex: TPageIndex,
    ) {
        return hasPageMatchWordBoxes(pageMatchData) || hasRenderableCurrentMatchGeometry(currentMatchValue, pageIndex);
    }

    function hasRenderedSearchGeometry(container: HTMLElement, currentMatchValue: IPdfSearchMatch | null, pageIndex: TPageIndex) {
        if (!container.querySelector('.pdf-word-box')) {
            return false;
        }

        if (currentMatchValue?.pageIndex === pageIndex) {
            return Boolean(container.querySelector('.pdf-word-box--current'));
        }

        return true;
    }

    function hasUsablePdfTextContent(textContent: IPdfTextContent | null) {
        return Boolean(textContent?.items.some((item) => 'str' in item && String(item.str ?? '').trim().length > 0));
    }

    async function getPdfTextContentSource(pdfPage: IPdfPage, signal?: AbortSignal): Promise<TTextLayerTextContentSource> {
        return awaitWithAbort(pdfPage.getTextContent(PDF_TEXT_LAYER_OPTIONS), signal);
    }

    function exposeMarkedContentNames(structure: HTMLElement, textLayerDiv: HTMLElement) {
        const owners = structure.querySelectorAll<HTMLElement>('[aria-owns]');
        if (owners.length === 0) {
            return;
        }
        let elementsById: Map<string, Element> | null = null;
        for (const element of owners) {
            if (element.hasAttribute('aria-label')) {
                continue;
            }
            const ownedIds = element.getAttribute('aria-owns')?.split(/\s+/u).filter(Boolean) ?? [];
            if (ownedIds.length === 0) {
                continue;
            }
            if (elementsById === null) {
                elementsById = new Map();
                for (const candidate of textLayerDiv.querySelectorAll('[id]')) {
                    const id = candidate.id;
                    if (id && !elementsById.has(id)) {
                        elementsById.set(id, candidate);
                    }
                }
            }
            const text = ownedIds
                .map((id) => elementsById!.get(id)?.textContent ?? '')
                .join(' ')
                .replace(/\s+/gu, ' ')
                .trim();
            if (text) {
                element.setAttribute('aria-label', text);
            }
        }
    }

    function getCurrentTime() {
        return typeof performance !== 'undefined' ? performance.now() : Date.now();
    }

    function runPendingHighlightRefresh(flushSearchHighlightRefresh: (root: HTMLElement | null, refreshVersion: number) => void) {
        const pendingRoot = pageHighlightState.pendingRoot;
        pageHighlightState.pendingRoot = null;
        if (pendingRoot) {
            flushSearchHighlightRefresh(pendingRoot, pageHighlightState.refreshVersion);
        }
    }

    function shouldPauseHighlightRefreshSlice(processedPages: number, sliceStartedAt: number) {
        const elapsed = getCurrentTime() - sliceStartedAt;
        return processedPages >= HIGHLIGHT_REFRESH_MAX_PAGES_PER_SLICE || elapsed >= HIGHLIGHT_REFRESH_BUDGET_MS;
    }

    function pageHasSearchMatches(pageMatchData: IPdfPageMatches | null) {
        return Boolean(pageMatchData && pageMatchData.matches.length > 0);
    }

    // The page resource marks a text layer ready once its page accepted it.
    function isTextLayerReady(textLayerDiv: HTMLElement) {
        return textLayerDiv.dataset?.pdfTextLayerReady === 'true';
    }

    function deferSearchHighlightsUntilTextLayerReady(
        pageNumber: number,
        textLayerDiv: HTMLElement,
        pageMatchData: IPdfPageMatches | null,
    ) {
        if (!pageHasSearchMatches(pageMatchData) || isTextLayerReady(textLayerDiv)) {
            return false;
        }

        pageHighlightState.signatureByPage.delete(pageNumber);
        clearTextLayerIndexCache(textLayerDiv);
        return true;
    }

    // Only the page that actually painted the last current mark needs to
    // relinquish it. Do this before the next frame can show both marks.
    function onCurrentMatchPainted(element: HTMLElement, match: IPdfSearchMatch) {
        const active = toValue(deps.currentSearchMatch);
        if (!active || active.pageIndex !== match.pageIndex || paintedCurrentPage === active.pageIndex) {
            return;
        }
        const previous = paintedCurrentPage;
        paintedCurrentPage = active.pageIndex;
        if (previous === null) {
            return;
        }
        const container = resolveViewportContainer(element)?.querySelector<HTMLElement>(`.page_container[data-page="${previous + 1}"]`);
        if (container) {
            refreshSearchHighlightsForPage(container, previous + 1, toValue(deps.searchPageMatches).get(previous) ?? null, active, true);
        }
    }

    function refreshSearchHighlightsForPage(
        container: HTMLElement,
        mountedPageNumber: number,
        pageMatchData: IPdfPageMatches | null,
        currentMatchValue: IPdfSearchMatch | null,
        currentMatchPresentationReady: boolean,
    ) {
        const pageIndex = pageNumberToPageIndex(requirePageNumber(mountedPageNumber));
        const textLayerDiv = container.querySelector<HTMLElement>('.text-layer');
        if (!textLayerDiv) {
            pageHighlightState.signatureByPage.delete(mountedPageNumber);
            return;
        }

        // A search navigation changes the current mark before the target page's
        // text layer has committed. Keep the outgoing current mark until the
        // target can paint its replacement. Clearing it here exposes a stale
        // page with no visible match during the real compositor handoff.
        const targetPageNumber = currentMatchValue ? currentMatchValue.pageIndex + 1 : null;
        if (
            !currentMatchPresentationReady &&
            targetPageNumber !== null &&
            mountedPageNumber !== targetPageNumber &&
            container.querySelector('.pdf-search-highlight--current')
        ) {
            return;
        }

        const hasGeometryHighlights = hasSearchGeometryForPage(pageMatchData, currentMatchValue, pageIndex);
        if (!hasGeometryHighlights && deferSearchHighlightsUntilTextLayerReady(mountedPageNumber, textLayerDiv, pageMatchData)) {
            return;
        }

        const signature = buildPageHighlightSignature(pageMatchData, hasGeometryHighlights ? currentMatchValue : null);
        const previousSignature = pageHighlightState.signatureByPage.get(mountedPageNumber);
        if (
            previousSignature === signature &&
            (!hasGeometryHighlights || hasRenderedSearchGeometry(container, currentMatchValue, pageIndex))
        ) {
            if (!hasGeometryHighlights) {
                highlightPage(textLayerDiv, pageMatchData, currentMatchValue);
            }
            return;
        }

        try {
            if (hasGeometryHighlights) {
                clearHighlights(textLayerDiv);
                renderWordBoxesForPageMatch(
                    container,
                    pageMatchData,
                    currentMatchValue,
                    pageIndex,
                    renderedTextLayers.get(textLayerDiv)?.viewport,
                );
                hasDirtyHighlights = true;
            } else if (pageMatchData && pageMatchData.matches.length > 0) {
                highlightPage(textLayerDiv, pageMatchData, currentMatchValue);
                clearWordBoxes(container);
                hasDirtyHighlights = true;
            } else {
                clearHighlights(textLayerDiv);
                clearWordBoxes(container);
            }
        } catch (error) {
            BrowserLogger.warn('pdf-text-layer', 'Failed to refresh search highlights', {
                pageNumber: mountedPageNumber,
                error,
            });
        }

        pageHighlightState.signatureByPage.set(mountedPageNumber, signature);
    }

    function scheduleSearchHighlightRefresh(containerRoot: HTMLElement) {
        if (!isSearchHighlightActive(toValue(deps.searchPageMatches), toValue(deps.currentSearchMatch)) && !hasDirtyHighlights) {
            if (pageHighlightState.rafId !== 0 && typeof window !== 'undefined') {
                window.cancelAnimationFrame(pageHighlightState.rafId);
                pageHighlightState.rafId = 0;
            }
            if (pageHighlightState.continuationRafId !== 0 && typeof window !== 'undefined') {
                window.cancelAnimationFrame(pageHighlightState.continuationRafId);
                pageHighlightState.continuationRafId = 0;
            }
            pageHighlightState.pendingRoot = null;
            return;
        }

        const scheduleContinuation = (callback: () => void) => {
            if (typeof window === 'undefined' || typeof window.requestAnimationFrame !== 'function') {
                callback();
                return;
            }

            pageHighlightState.continuationRafId = window.requestAnimationFrame(() => {
                pageHighlightState.continuationRafId = 0;
                callback();
            });
        };

        const flushSearchHighlightRefresh = (root: HTMLElement | null, refreshVersion: number) => {
            if (!root || ('isConnected' in root && root.isConnected === false)) {
                return;
            }

            const searchMatchesValue = toValue(deps.searchPageMatches);
            const currentMatchValue = toValue(deps.currentSearchMatch);
            const searchActive = isSearchHighlightActive(searchMatchesValue, currentMatchValue);
            if (!searchActive && !hasDirtyHighlights) {
                return;
            }

            const pageContainers = Array.from(root.querySelectorAll<HTMLElement>('.page_container'));
            const currentMatchPresentationReady =
                currentMatchValue === null ||
                pageContainers.some((pageContainer) => {
                    if (pageContainer.dataset.page !== String(currentMatchValue.pageIndex + 1)) {
                        return false;
                    }
                    const textLayerDiv = pageContainer.querySelector<HTMLElement>('.text-layer');
                    return textLayerDiv !== null && isTextLayerReady(textLayerDiv);
                });
            let nextIndex = 0;

            const processSlice = () => {
                if (refreshVersion !== pageHighlightState.refreshVersion) {
                    runPendingHighlightRefresh(flushSearchHighlightRefresh);
                    return;
                }

                const sliceStartedAt = getCurrentTime();

                measureDevPerf(
                    'pdf:highlight-refresh-slice',
                    () => {
                        let processedPages = 0;

                        while (nextIndex < pageContainers.length) {
                            const container = pageContainers[nextIndex]!;
                            nextIndex += 1;
                            processedPages += 1;

                            const mountedPageNumber = Number.parseInt(container.dataset.page ?? '', 10);
                            if (!Number.isFinite(mountedPageNumber) || mountedPageNumber < 1) {
                                continue;
                            }

                            const pageIndex = pageNumberToPageIndex(requirePageNumber(mountedPageNumber));
                            const pageMatchData = searchMatchesValue?.get(pageIndex) ?? null;
                            refreshSearchHighlightsForPage(
                                container,
                                mountedPageNumber,
                                pageMatchData,
                                currentMatchValue,
                                currentMatchPresentationReady,
                            );

                            if (shouldPauseHighlightRefreshSlice(processedPages, sliceStartedAt)) {
                                break;
                            }
                        }
                    },
                    {
                        thresholdMs: 8,
                        details: {
                            mountedPages: pageContainers.length,
                            remainingPages: Math.max(0, pageContainers.length - nextIndex),
                        },
                    },
                );

                if (nextIndex < pageContainers.length) {
                    scheduleContinuation(processSlice);
                    return;
                }

                if (pageHighlightState.pendingRoot && pageHighlightState.pendingRoot !== root) {
                    runPendingHighlightRefresh(flushSearchHighlightRefresh);
                    return;
                }

                if (!searchActive && !isSearchHighlightActive(toValue(deps.searchPageMatches), toValue(deps.currentSearchMatch))) {
                    hasDirtyHighlights = false;
                    paintedCurrentPage = null;
                    pageHighlightState.signatureByPage.clear();
                }
            };

            processSlice();
        };

        pageHighlightState.pendingRoot = containerRoot;
        pageHighlightState.refreshVersion += 1;

        if (pageHighlightState.continuationRafId !== 0) {
            return;
        }

        if (typeof window === 'undefined' || typeof window.requestAnimationFrame !== 'function') {
            const root = pageHighlightState.pendingRoot;
            pageHighlightState.pendingRoot = null;
            flushSearchHighlightRefresh(root, pageHighlightState.refreshVersion);
            return;
        }

        if (pageHighlightState.rafId !== 0) {
            return;
        }

        pageHighlightState.rafId = window.requestAnimationFrame(() => {
            pageHighlightState.rafId = 0;

            const root = pageHighlightState.pendingRoot;
            pageHighlightState.pendingRoot = null;
            flushSearchHighlightRefresh(root, pageHighlightState.refreshVersion);
        });
    }

    function canReuseTextLayer(pdfPage: IPdfPage, textLayerDiv: HTMLElement) {
        const rendered = renderedTextLayers.get(textLayerDiv);
        return Boolean(
            rendered?.textLayer &&
            rendered.pdfPage === pdfPage &&
            rendered.workingCopyPath === toValue(deps.workingCopyPath) &&
            rendered.documentRevisionToken === toValue(deps.documentRevisionToken),
        );
    }

    // A save can finish publishing the same page while the user drags over
    // it. Replacing even identical text nodes ends Chromium's native drag.
    function retainSelectedTextLayer(mounted: HTMLElement, staged: HTMLElement) {
        const current = renderedTextLayers.get(mounted);
        const next = renderedTextLayers.get(staged);
        if (
            !current?.textLayer ||
            !next?.textLayer ||
            current.workingCopyPath !== next.workingCopyPath ||
            current.pdfPage.pageNumber !== next.pdfPage.pageNumber ||
            Boolean(current.structTreeDom) !== Boolean(next.structTreeDom) ||
            current.structTreeAbortController ||
            next.structTreeAbortController ||
            mounted.lang !== staged.lang
        ) {
            return false;
        }
        // The drag moves the selection sentinel between lines. Compare the
        // actual page content, including line breaks, direction and geometry.
        const content = (layer: HTMLElement) => Array.from(layer.children).filter((node) => !node.classList.contains('end-of-content'));
        const before = content(mounted);
        const after = content(staged);
        if (before.length !== after.length || !before.every((node, index) => node.isEqualNode(after[index]!))) {
            return false;
        }
        current.pdfPage = next.pdfPage;
        current.documentRevisionToken = next.documentRevisionToken;
        current.viewport = next.viewport;
        current.textLayer.update({ viewport: next.viewport });
        if (next.structTreeLayer && next.structTreeDom) {
            current.annotationClearedUnsubscribe?.();
            current.annotationClearedUnsubscribe = null;
            current.structTreeLayer?.clearAnnotationOwnership?.();
            current.structTreeDom?.remove();
            next.annotationClearedUnsubscribe?.();
            next.annotationClearedUnsubscribe = null;
            next.structTreeDom.remove();
            const adoptedLayer = next.structTreeLayer;
            const adoptedDom = next.structTreeDom;
            next.structTreeLayer = null;
            next.structTreeDom = null;
            attachStructTreeDom(current, mounted, adoptedLayer, adoptedDom);
        }
        cleanupTextLayerDom(staged);
        return true;
    }

    function isElementConnected(element: HTMLElement) {
        return element.isConnected !== false;
    }

    function resolveViewportContainer(textLayerDiv: HTMLElement) {
        const explicitContainer = toValue(deps.viewportContainer);
        if (explicitContainer) {
            return explicitContainer;
        }
        if (!isElementConnected(textLayerDiv)) {
            return null;
        }
        return textLayerDiv.closest<HTMLElement>('.pdfViewer');
    }

    function isCurrentSearchMatchPage(pageNumber: number) {
        const currentMatch = toValue(deps.currentSearchMatch);
        return Boolean(currentMatch && currentMatch.pageIndex + 1 === pageNumber);
    }

    function isTextLayerRecordCurrent(record: IRenderedTextLayer, textLayerDiv: HTMLElement, requireConnected: boolean) {
        if (renderedTextLayers.get(textLayerDiv) !== record) {
            return false;
        }
        if (requireConnected && !isElementConnected(textLayerDiv)) {
            return false;
        }
        const pageContainer = textLayerDiv.closest<HTMLElement>('.page_container');
        if (!pageContainer) {
            return !requireConnected;
        }
        const mountedPage = pageContainer.dataset.page;
        return mountedPage === undefined || mountedPage === String(record.pdfPage.pageNumber);
    }

    function waitForScrollOrWake(pageNumber: number, viewportContainer: HTMLElement | null, signal?: AbortSignal) {
        if (signal?.aborted) {
            return Promise.reject(createAbortError());
        }
        if (!scrollActivity.isMotionActive(viewportContainer)) {
            return Promise.resolve();
        }
        return new Promise<void>((resolve, reject) => {
            const localAbort = new AbortController();
            let settled = false;
            const cleanup = () => {
                if (settled) {
                    return;
                }
                settled = true;
                signal?.removeEventListener('abort', onExternalAbort);
                const pageWakers = deferredTextLayerWakers.get(pageNumber);
                if (pageWakers) {
                    pageWakers.delete(wake);
                    if (pageWakers.size === 0) {
                        deferredTextLayerWakers.delete(pageNumber);
                    }
                }
            };
            const wake = () => {
                cleanup();
                localAbort.abort();
                resolve();
            };
            const onExternalAbort = () => {
                cleanup();
                localAbort.abort();
                reject(createAbortError());
            };
            const pageWakers = deferredTextLayerWakers.get(pageNumber) ?? new Set<() => void>();
            pageWakers.add(wake);
            deferredTextLayerWakers.set(pageNumber, pageWakers);
            signal?.addEventListener('abort', onExternalAbort, { once: true });

            scrollActivity.waitUntilSettled(viewportContainer, localAbort.signal).then(
                () => {
                    cleanup();
                    resolve();
                },
                (error) => {
                    if (settled) {
                        return;
                    }
                    cleanup();
                    reject(error);
                },
            );
        });
    }

    function syncStructTreeAnnotationLinks(textLayerDiv: HTMLElement | null, annotationLayerOverride?: HTMLElement | null) {
        if (!textLayerDiv) {
            return;
        }
        const record = renderedTextLayers.get(textLayerDiv);
        const structTreeLayer = record?.structTreeLayer;
        if (!record || !structTreeLayer) {
            return;
        }
        const pageContainer = textLayerDiv.closest<HTMLElement>(pdfViewerDomSelectors.pageContainer);
        const annotationLayerDiv =
            annotationLayerOverride ?? pageContainer?.querySelector<HTMLElement>(pdfViewerDomSelectors.annotationLayer) ?? null;
        if (pageContainer) {
            record.annotationClearedUnsubscribe?.();
            record.annotationClearedUnsubscribe = registerPdfAnnotationLayerClearedListener(pageContainer, () => {
                if (renderedTextLayers.get(textLayerDiv) === record && record.structTreeLayer === structTreeLayer) {
                    structTreeLayer.clearAnnotationOwnership?.();
                }
            });
        }
        const requireConnected = isElementConnected(textLayerDiv);
        if (typeof structTreeLayer.reconcileAnnotations === 'function') {
            void Promise.resolve(
                structTreeLayer.reconcileAnnotations(annotationLayerDiv, {
                    isLinkEligible: isEligibleForStructTreeLinkOwnership,
                }),
            )
                .then(() => {
                    if (!isTextLayerRecordCurrent(record, textLayerDiv, requireConnected) || record.structTreeLayer !== structTreeLayer) {
                        structTreeLayer.clearAnnotationOwnership?.();
                    }
                })
                .catch((error) => {
                    if (!isCancellationError(error)) {
                        BrowserLogger.warn('pdf-text-layer', 'Failed to reconcile PDF structure tree annotation ARIA attributes', error);
                    }
                });
            return;
        }
        if (typeof structTreeLayer.getAriaAttributes !== 'function' || !annotationLayerDiv) {
            return;
        }
        const anchors = Array.from(
            annotationLayerDiv.querySelectorAll<HTMLAnchorElement>('.linkAnnotation a[data-element-id], .linkAnnotation a[id]'),
        );
        if (anchors.length === 0) {
            return;
        }
        for (const anchor of anchors) {
            const annotationId = anchor.dataset.elementId || anchor.id;
            if (!annotationId) {
                continue;
            }
            const enableLinkOwnership = isEligibleForStructTreeLinkOwnership(anchor);
            void Promise.resolve(structTreeLayer.getAriaAttributes(annotationId, { enableLinkOwnership }))
                .then((ariaAttributes) => {
                    if (
                        !ariaAttributes ||
                        !isTextLayerRecordCurrent(record, textLayerDiv, requireConnected) ||
                        record.structTreeLayer !== structTreeLayer ||
                        !annotationLayerDiv.contains(anchor)
                    ) {
                        return;
                    }
                    for (const [key, value] of ariaAttributes) {
                        if ((key === 'aria-label' || key === 'aria-labelledby') && value.trim().length === 0) {
                            continue;
                        }
                        anchor.setAttribute(key, value);
                    }
                })
                .catch((error) => {
                    if (!isCancellationError(error)) {
                        BrowserLogger.warn('pdf-text-layer', 'Failed to apply PDF structure tree link ARIA attributes', error);
                    }
                });
        }
    }

    function attachStructTreeDom(
        record: IRenderedTextLayer,
        textLayerDiv: HTMLElement,
        structTreeLayer: IPdfStructTreeLayer,
        structTreeDom: HTMLElement,
    ) {
        const pageContainer = textLayerDiv.closest<HTMLElement>(pdfViewerDomSelectors.pageContainer);
        pageContainer?.querySelector<HTMLElement>('.structTree')?.remove();
        structTreeLayer.updateTextLayer(textLayerDiv);
        exposeMarkedContentNames(structTreeDom, textLayerDiv);
        const structureHost = pageContainer?.querySelector<HTMLElement>('.page_canvas__render-layer, .page_canvas');
        structureHost?.append(structTreeDom);
        record.structTreeDom = structTreeDom;
        record.structTreeLayer = structTreeLayer;
        syncStructTreeAnnotationLinks(textLayerDiv);
    }

    async function loadStructTreeDom(
        record: IRenderedTextLayer,
        signal?: AbortSignal,
        pageOverride?: IPdfPage,
    ): Promise<{
        structTreeLayer: IPdfStructTreeLayer;
        structTreeDom: HTMLElement;
    } | null> {
        const pdfPage = pageOverride ?? record.pdfPage;
        const { viewport } = record;
        if (typeof pdfPage.getStructTree !== 'function') {
            return null;
        }
        try {
            const structTreeLayer = createPdfStructTreeLayer({
                page: pdfPage,
                rawDims: viewport.rawDims,
                identityScope: record.identityScope,
            });
            throwIfAborted(signal);
            const renderedStructure = await awaitWithAbort(structTreeLayer.render(), signal);
            throwIfAborted(signal);
            const structTreeDom = typeof HTMLElement !== 'undefined' && renderedStructure instanceof HTMLElement ? renderedStructure : null;
            return structTreeDom
                ? {
                      structTreeLayer,
                      structTreeDom,
                  }
                : null;
        } catch (structureError) {
            if (!signal?.aborted) {
                BrowserLogger.warn('pdf-text-layer', 'PDF structure tree unavailable', structureError);
            }
            return null;
        }
    }

    function isCancellationError(error: unknown) {
        const name = error && typeof error === 'object' ? (error as { name?: unknown }).name : undefined;
        return isAbortError(error) || name === 'RenderingCancelledException';
    }

    function scheduleDeferredStructTreeHydration(record: IRenderedTextLayer, textLayerDiv: HTMLElement) {
        if (typeof record.pdfPage.getStructTree !== 'function') {
            return;
        }
        const controller = new AbortController();
        record.structTreeAbortController = controller;
        activeDeferredStructTreeControllers.add(controller);
        const documentTeardown = readPdfPageDocumentTeardownSignal(record.pdfPage);
        const combinedSignal = documentTeardown ? AbortSignal.any([controller.signal, documentTeardown]) : controller.signal;

        void (async () => {
            let lease: IPdfDocumentPageLease | null = null;
            try {
                while (scrollActivity.isMotionActive(resolveViewportContainer(textLayerDiv))) {
                    await scrollActivity.waitUntilSettled(resolveViewportContainer(textLayerDiv), combinedSignal);
                    if (combinedSignal.aborted || renderedTextLayers.get(textLayerDiv) !== record) {
                        return;
                    }
                }
                if (combinedSignal.aborted || !isTextLayerRecordCurrent(record, textLayerDiv, true)) {
                    return;
                }
                let pageForStructure: IPdfPage = record.pdfPage;
                if (deps.leasePage) {
                    lease = await deps.leasePage(requirePageNumber(record.pdfPage.pageNumber));
                    if (combinedSignal.aborted || !isTextLayerRecordCurrent(record, textLayerDiv, true) || lease.page !== record.pdfPage) {
                        return;
                    }
                    pageForStructure = lease.page;
                }
                const result = await loadStructTreeDom(record, combinedSignal, pageForStructure);
                if (!result || combinedSignal.aborted || !isTextLayerRecordCurrent(record, textLayerDiv, true)) {
                    return;
                }
                attachStructTreeDom(record, textLayerDiv, result.structTreeLayer, result.structTreeDom);
            } catch (error) {
                if (!combinedSignal.aborted && !isCancellationError(error)) {
                    BrowserLogger.warn('pdf-text-layer', 'Deferred PDF structure tree hydration failed', error);
                }
            } finally {
                lease?.release();
                activeDeferredStructTreeControllers.delete(controller);
                if (record.structTreeAbortController === controller) {
                    record.structTreeAbortController = null;
                }
            }
        })();
    }

    /**
     * Renders the page's text into `textLayerDiv`. A scale or rotation step
     * updates the mounted spans in place, so selections survive it; a content
     * change rebuilds them. A rebuild that fails or is cancelled clears what it
     * started, unless a newer render took the element over.
     */
    async function renderTextLayer(
        pdfPage: IPdfPage,
        textLayerDiv: HTMLElement,
        viewport: ReturnType<IPdfPage['getViewport']>,
        signal?: AbortSignal,
        renderOptions?: { eagerTextLayer?: boolean | undefined },
    ) {
        throwIfAborted(signal);

        const rendered = renderedTextLayers.get(textLayerDiv);
        if (rendered?.textLayer && canReuseTextLayer(pdfPage, textLayerDiv)) {
            rendered.structTreeLayer?.clearAnnotationOwnership?.();
            rendered.textLayer.update({ viewport });
            rendered.viewport = viewport;
            syncTextLayerSelectionHost(textLayerDiv);
            return;
        }

        cleanupTextLayerDom(textLayerDiv);
        const identityScope = ensurePdfPageIdentityScope(textLayerDiv);
        const record: IRenderedTextLayer = {
            textLayer: null,
            structTreeDom: null,
            structTreeLayer: null,
            structTreeAbortController: null,
            annotationClearedUnsubscribe: null,
            identityScope,
            pdfPage,
            viewport,
            workingCopyPath: toValue(deps.workingCopyPath),
            documentRevisionToken: toValue(deps.documentRevisionToken),
        };
        renderedTextLayers.set(textLayerDiv, record);
        textLayerDiv.closest<HTMLElement>('.page_container')?.querySelector<HTMLElement>('.structTree')?.remove();
        // Mutable page scale belongs to the page shell. Layer-local copies can
        // outlive their render request and corrupt geometry after a fit change.
        textLayerDiv.style.removeProperty(PDF_PAGE_SCALE_CSS_VARS.scaleFactor);
        textLayerDiv.style.removeProperty(PDF_PAGE_SCALE_CSS_VARS.userUnit);
        textLayerDiv.style.removeProperty(PDF_PAGE_SCALE_CSS_VARS.totalScaleFactor);
        try {
            await buildTextLayer(record, textLayerDiv, signal, renderOptions);
        } catch (error) {
            if (renderedTextLayers.get(textLayerDiv) === record) {
                cleanupTextLayerDom(textLayerDiv);
            }
            // A readable page can lack reliable glyph metrics. Only an explicit
            // text decline leaves it without spans. Other failures still offer Retry.
            if (error instanceof UnsupportedPdfPageTextError) {
                return;
            }
            throw error;
        }
    }

    async function resolveTextContentSource(record: IRenderedTextLayer, signal?: AbortSignal): Promise<TTextLayerTextContentSource> {
        const { pdfPage, viewport, workingCopyPath, documentRevisionToken } = record;
        const pageNumber = requirePageNumber(pdfPage.pageNumber);
        if (!workingCopyPath || !documentRevisionToken) {
            return getPdfTextContentSource(pdfPage, signal);
        }
        const cachedPageOcrAvailability = peekPageOcrData(workingCopyPath, documentRevisionToken, pageNumber);
        if (cachedPageOcrAvailability === false) {
            return getPdfTextContentSource(pdfPage, signal);
        }
        let hasOcrFallbackForPage = cachedPageOcrAvailability === true;
        if (cachedPageOcrAvailability === null) {
            try {
                hasOcrFallbackForPage = await awaitWithAbort(hasPageOcrData(workingCopyPath, documentRevisionToken, pageNumber), signal);
                throwIfAborted(signal);
            } catch (ocrAvailabilityError) {
                if (signal?.aborted) {
                    throw ocrAvailabilityError;
                }
                BrowserLogger.warn('pdf-text-layer', 'OCR availability check failed', ocrAvailabilityError);
            }
        }
        if (!hasOcrFallbackForPage) {
            return getPdfTextContentSource(pdfPage, signal);
        }
        // Native PDF text wins; OCR text stands in only for a page without any.
        const pageTextContent = await awaitWithAbort(pdfPage.getTextContent(PDF_TEXT_LAYER_OPTIONS), signal).catch((error: unknown) => {
            if (error instanceof UnsupportedPdfPageTextError) {
                return { items: [], styles: {}, lang: null };
            }
            throw error;
        });
        throwIfAborted(signal);
        if (hasUsablePdfTextContent(pageTextContent)) {
            return pageTextContent;
        }
        try {
            const ocrTextContent = await awaitWithAbort(
                getOcrTextContent(workingCopyPath, documentRevisionToken, pageNumber, viewport),
                signal,
            );
            throwIfAborted(signal);
            if (ocrTextContent) {
                return ocrTextContent;
            }
        } catch (ocrError) {
            if (signal?.aborted) {
                throw ocrError;
            }
            BrowserLogger.warn('pdf-text-layer', 'OCR text content failed', ocrError);
        }
        return pageTextContent;
    }

    async function buildTextLayer(
        record: IRenderedTextLayer,
        textLayerDiv: HTMLElement,
        signal?: AbortSignal,
        renderOptions?: { eagerTextLayer?: boolean | undefined },
    ) {
        const { pdfPage, viewport } = record;
        const wasConnected = isElementConnected(textLayerDiv);

        // Defer non-essential text extraction and DOM span creation while the
        // viewport is actively scrolling/zooming so scrolled-past pages abort
        // before reading page text or updating the DOM. Serialize background
        // text hydration (1 page at a time) so it never saturates utility
        // worker lanes needed by raster rendering. Search target and
        // prioritized pages stay eager and unthrottled.
        const isBackgroundBuild = renderOptions?.eagerTextLayer !== true && !isCurrentSearchMatchPage(pdfPage.pageNumber);
        let releaseBackgroundSlot: (() => void) | null = null;
        if (isBackgroundBuild) {
            for (;;) {
                const viewportContainer = resolveViewportContainer(textLayerDiv);
                if (viewportContainer && scrollActivity.isMotionActive(viewportContainer)) {
                    await waitForScrollOrWake(pdfPage.pageNumber, viewportContainer, signal);
                    if (!isTextLayerRecordCurrent(record, textLayerDiv, wasConnected)) {
                        throw createAbortError();
                    }
                    throwIfAborted(signal);
                }
                releaseBackgroundSlot = await acquireBackgroundTextBuildSlot(signal);
                if (!isTextLayerRecordCurrent(record, textLayerDiv, wasConnected) || signal?.aborted) {
                    releaseBackgroundSlot();
                    releaseBackgroundSlot = null;
                    throw createAbortError();
                }
                const currentViewport = resolveViewportContainer(textLayerDiv);
                if (currentViewport && scrollActivity.isMotionActive(currentViewport)) {
                    releaseBackgroundSlot();
                    releaseBackgroundSlot = null;
                    continue;
                }
                break;
            }
        }

        let textLayer: IPdfTextLayer | null = null;
        let textLayerPublished = false;
        try {
            const rawTextContentSource = await resolveTextContentSource(record, signal);
            throwIfAborted(signal);
            if (!isTextLayerRecordCurrent(record, textLayerDiv, wasConnected)) {
                throw createAbortError();
            }
            const textContentSource: TTextLayerTextContentSource = coalescePdfTextLayerContent(rawTextContentSource);

            const createdTextLayer = createPdfTextLayer({
                textContentSource,
                container: textLayerDiv,
                viewport,
                identityScope: record.identityScope,
            });
            textLayer = createdTextLayer;
            const abortTextLayer = () => {
                createdTextLayer.cancel();
            };
            signal?.addEventListener('abort', abortTextLayer, { once: true });
            try {
                await createdTextLayer.render();
            } finally {
                signal?.removeEventListener('abort', abortTextLayer);
            }
            releaseBackgroundSlot?.();
            releaseBackgroundSlot = null;

            throwIfAborted(signal);
            if (!isTextLayerRecordCurrent(record, textLayerDiv, wasConnected)) {
                throw createAbortError();
            }

            const deferStructTree =
                typeof pdfPage.getStructTree === 'function' && scrollActivity.isMotionActive(resolveViewportContainer(textLayerDiv));
            const structTreeResult = deferStructTree ? null : await loadStructTreeDom(record, signal);

            // A render that waited on optional structure past a cleanup, reuse, or
            // a newer render of this element publishes nothing.
            if (!isTextLayerRecordCurrent(record, textLayerDiv, wasConnected)) {
                throw createAbortError();
            }
            throwIfAborted(signal);
            if (structTreeResult) {
                attachStructTreeDom(record, textLayerDiv, structTreeResult.structTreeLayer, structTreeResult.structTreeDom);
            }

            const heldTextLayerPublication = isAutomationSession()
                ? (Reflect.get(window, '__heldTextLayerPublication') as Promise<unknown> | undefined)
                : undefined;
            if (heldTextLayerPublication) {
                document.body.dataset.textLayerPublication = 'held';
                await awaitWithAbort(heldTextLayerPublication, signal);
                if (!isTextLayerRecordCurrent(record, textLayerDiv, wasConnected)) {
                    throw createAbortError();
                }
                throwIfAborted(signal);
            }
            registerTextLayerTextMapping(textLayerDiv, textLayer);
            record.textLayer = textLayer;
            textLayerPublished = true;
            setupTextLayer(textLayerDiv);
            if (heldTextLayerPublication) {
                document.body.dataset.textLayerPublication = 'published';
            }

            if (deferStructTree) {
                scheduleDeferredStructTreeHydration(record, textLayerDiv);
            }
        } finally {
            releaseBackgroundSlot?.();
            releaseBackgroundSlot = null;
            if (!textLayerPublished) {
                textLayer?.cancel();
            }
        }
    }

    function applyPageSearchHighlights(container: HTMLElement, textLayerDiv: HTMLElement, pageNumber: number, viewport?: IPdfViewport) {
        const pageIndex = pageNumberToPageIndex(requirePageNumber(pageNumber));
        const searchMatches = toValue(deps.searchPageMatches);
        const currentMatch = toValue(deps.currentSearchMatch) ?? null;
        if (!isSearchHighlightActive(searchMatches, currentMatch)) {
            if (!hasDirtyHighlights) {
                return;
            }
            clearHighlights(textLayerDiv);
            clearWordBoxes(container);
            pageHighlightState.signatureByPage.set(pageNumber, buildPageHighlightSignature(null, currentMatch));
            return;
        }

        const pageMatchData = searchMatches.get(pageIndex) ?? null;
        if (!pageMatchData || pageMatchData.matches.length === 0) {
            clearHighlights(textLayerDiv);
            clearWordBoxes(container);
            pageHighlightState.signatureByPage.set(pageNumber, buildPageHighlightSignature(pageMatchData, currentMatch));
            return;
        }

        const hasGeometryHighlights = hasSearchGeometryForPage(pageMatchData, currentMatch, pageIndex);
        if (!hasGeometryHighlights && deferSearchHighlightsUntilTextLayerReady(pageNumber, textLayerDiv, pageMatchData)) {
            return;
        }

        const signature = buildPageHighlightSignature(pageMatchData, hasGeometryHighlights ? currentMatch : null);
        if (hasGeometryHighlights) {
            clearHighlights(textLayerDiv);
            renderWordBoxesForPageMatch(container, pageMatchData, currentMatch, pageIndex, viewport);
            hasDirtyHighlights = true;
            pageHighlightState.signatureByPage.set(pageNumber, signature);
            return;
        }

        const highlightResult = highlightPage(textLayerDiv, pageMatchData, currentMatch);
        hasDirtyHighlights = true;

        const isCssHighlightMode = getHighlightMode() === 'css';
        const hasInTextHighlights =
            isCssHighlightMode || highlightResult.elements.length > 0 || highlightResult.currentMatchRanges.length > 0;

        if (!hasInTextHighlights && pageMatchData && pageMatchData.matches.length > 0) {
            renderWordBoxesForPageMatch(container, pageMatchData, currentMatch, pageIndex);
        } else {
            clearWordBoxes(container);
        }

        pageHighlightState.signatureByPage.set(pageNumber, signature);
    }

    function applyAllSearchHighlights(containerRoot: HTMLElement) {
        scheduleSearchHighlightRefresh(containerRoot);
    }

    /** The one teardown of a text-layer element: selection, spans, structure and mapping. */
    function cleanupTextLayerDom(textLayerDiv: HTMLElement) {
        teardownTextLayer(textLayerDiv);
        const rendered = renderedTextLayers.get(textLayerDiv);
        if (rendered?.structTreeAbortController) {
            rendered.structTreeAbortController.abort();
            activeDeferredStructTreeControllers.delete(rendered.structTreeAbortController);
            rendered.structTreeAbortController = null;
        }
        rendered?.annotationClearedUnsubscribe?.();
        rendered?.structTreeLayer?.clearAnnotationOwnership?.();
        rendered?.structTreeDom?.remove();
        if (rendered) {
            rendered.annotationClearedUnsubscribe = null;
            rendered.textLayer?.cancel();
            rendered.textLayer = null;
            rendered.structTreeLayer = null;
        }
        renderedTextLayers.delete(textLayerDiv);
        clearHighlights(textLayerDiv);
        clearPdfTextLayerTransformScale(textLayerDiv);
        textLayerDiv.innerHTML = '';
        clearTextLayerTextMapping(textLayerDiv);

        const pageContainer = textLayerDiv.closest<HTMLElement>('.page_container');
        const pageNumber = Number.parseInt(pageContainer?.dataset.page ?? '', 10);
        if (Number.isFinite(pageNumber) && pageNumber > 0) {
            pageHighlightState.signatureByPage.delete(pageNumber);
        }
    }

    function clearOcrDebug(container: HTMLElement) {
        clearOcrDebugBoxes(container);
    }

    function scheduleRenderOcrDebugBoxes(
        container: HTMLElement,
        pageNumber: TPageNumber,
        wcPath: TDocumentRef,
        documentRevisionToken: TDocumentRevisionToken,
        viewport: ReturnType<IPdfPage['getViewport']>,
        rawPageWidth: number,
        rawPageHeight: number,
    ) {
        guardAsync(renderOcrDebugBoxes(container, pageNumber, wcPath, documentRevisionToken, viewport, rawPageWidth, rawPageHeight), {
            category: 'background-diagnostic',
            scope: 'pdf-renderer',
            message: `Failed to render OCR debug overlays for page ${pageNumber}`,
        });
    }

    function scheduleOcrDebugForPage(
        pageNumber: TPageNumber,
        context: {
            container: HTMLElement;
            renderResult: {
                viewport: ReturnType<IPdfPage['getViewport']>;
                rawDims: {
                    pageWidth: number;
                    pageHeight: number;
                };
            };
        },
    ) {
        if (!isOcrDebugEnabled()) {
            return;
        }

        const wcPath = toValue(deps.workingCopyPath);
        const documentRevisionToken = toValue(deps.documentRevisionToken);
        if (!wcPath || !documentRevisionToken) {
            return;
        }

        const { viewport, rawDims } = context.renderResult;
        scheduleRenderOcrDebugBoxes(
            context.container,
            pageNumber,
            wcPath,
            documentRevisionToken,
            viewport,
            rawDims.pageWidth,
            rawDims.pageHeight,
        );
    }

    return {
        canReuseTextLayer,
        retainSelectedTextLayer,
        renderTextLayer,
        syncStructTreeAnnotationLinks,
        wakeDeferredTextLayer,
        applyPageSearchHighlights,
        applyAllSearchHighlights,
        cleanupTextLayerDom,
        clearOcrDebug,
        isOcrDebugEnabled,
        renderOcrDebugBoxes,
        scheduleRenderOcrDebugBoxes,
        scheduleOcrDebugForPage,
    };
};
