import type { Ref } from 'vue';
import type { IDocumentPageSource, IDocumentRenderLease } from '@app/modules/document-viewer/source/documentPageSource';
import {
    DEFAULT_DOCUMENT_THUMBNAIL_ITEM_CHROME_HEIGHT,
    DocumentThumbnailLayout,
    resolveDocumentThumbnailAspectRatio,
    type IDocumentThumbnailVirtualRange,
} from '@app/modules/document-viewer/thumbnails/documentThumbnailLayout';
import {
    resolveThumbnailHorizontalInsetsFromStyles,
    resolveThumbnailItemChromeHeightFromStyles,
    resolveThumbnailOutputScale,
    resolveThumbnailOverscanMetrics,
    resolveThumbnailRasterWidth,
} from '@app/modules/document-viewer/thumbnails/documentThumbnailRenderMetrics';
import { useEventListener, useResizeObserver } from '@vueuse/core';
import { getHostCapability } from '@app/utils/getHostCapability';
import { getPerformanceProfile } from '@app/utils/performanceProfile';
import { resolveDocumentWheelInteraction } from '@app/modules/document-viewer/input/documentWheelInteraction';
import {
    createDocumentViewportWritePort,
    observeDocumentViewportWheelInteraction,
} from '@app/modules/document-viewer/runtime/documentViewportWritePort';
import { documentViewportScrollActivity } from '@app/modules/document-viewer/runtime/documentViewportScrollActivity';
import {
    createDocumentThumbnailScheduler,
    type IDocumentThumbnailCommittedState,
    type IDocumentThumbnailDemand,
} from '@app/modules/document-viewer/thumbnails/createDocumentThumbnailScheduler';
import {
    DOCUMENT_THUMBNAIL_AUTO_FOLLOW_COOLDOWN_MS,
    DOCUMENT_THUMBNAIL_PROGRAMMATIC_SCROLL_GUARD_MS,
    resolveDocumentThumbnailPageBounds,
    resolveDocumentThumbnailRevealScrollTop,
} from '@app/modules/document-viewer/thumbnails/documentThumbnailViewport';

const MIN_CSS_WIDTH = 96;
// Reader rows put the page next to its metadata. The same width drives the
// visible frame, the virtual stride and the thumbnail provider's demand.
const INLINE_FRAME_SHARE = 0.38;
const CURRENT_NEIGHBOR_COUNT = 2;
const MANUAL_SCROLL_KEYS = new Set(['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' ']);
/**
 * The scheduler re-queues a page after every failed render, so a page that
 * always fails would retry forever. Three consecutive failures of the same
 * request is the point where a retry has stopped looking transient, so that is
 * where the controller stops asking and surfaces the error instead.
 */
const RENDER_ATTEMPT_LIMIT = 3;

export interface IDocumentThumbnailVirtualItem {
    aspectRatio: string;
    height: number;
    pageNumber: number;
    top: number;
}

interface IRenderFailure {
    attempts: number;
    widthPx: number;
}

interface IDocumentThumbnailScrollAnchor {
    page: number;
    ratio: number;
}

/** Where a placement puts the rail: a semantic anchor, a page to reveal, or an offset in a segment. */
type TDocumentThumbnailPlacementTarget =
    { anchor: IDocumentThumbnailScrollAnchor } | { revealPage: number } | { segmentIndex: number; top: number };

export interface IDocumentThumbnailPlacement {
    /** The rail's scrollTop read back after the write. */
    applied: number;
    /** The patched track could not reach the requested offset. */
    clamped: boolean;
}

/** Each mounted rail root, mapped to its controller's placement at its last known anchor. */
const railAnchorPlacements = new WeakMap<HTMLElement, () => Promise<IDocumentThumbnailPlacement | null>>();

/**
 * Moving a rail's DOM resets its scroll offset without a scroll event. After
 * the move has patched, each rail inside the container places itself again at
 * its own semantic anchor.
 */
export function placeDocumentThumbnailRailsWithin(container: HTMLElement) {
    return Promise.all(
        Array.from(
            container.querySelectorAll<HTMLElement>('[data-document-thumbnail-rail]'),
            (root) => railAnchorPlacements.get(root)?.() ?? null,
        ),
    );
}

interface IUseDocumentThumbnailControllerOptions {
    currentPage: Ref<number>;
    inlineLabels: boolean;
    /** Defers distant first/middle/last slot-shape sampling on low-tier hosts until opening page paint settles. */
    deferSlotShapeSampling?: Ref<boolean> | undefined;
    isActive: Ref<boolean>;
    isResizing: Ref<boolean>;
    itemMetricsKey: Ref<unknown>;
    /** A page re-renders, keeping its thumbnail meanwhile, when its key changes. */
    pageRevision: Ref<((pageNumber: number) => string) | undefined>;
    scrollRoot: Ref<HTMLElement | null>;
    source: Ref<IDocumentPageSource | null>;
}

function prepareSurface(lease: IDocumentRenderLease, signal: AbortSignal) {
    if (typeof lease.surface !== 'string') {
        return Promise.resolve();
    }
    const image = new Image();
    image.src = lease.surface;
    if (typeof image.decode === 'function') {
        return image.decode().then(() => signal.throwIfAborted());
    }
    return new Promise<void>((resolve, reject) => {
        const abort = () => reject(signal.reason);
        signal.addEventListener('abort', abort, { once: true });
        image.onload = () => {
            signal.removeEventListener('abort', abort);
            resolve();
        };
        image.onerror = () => {
            signal.removeEventListener('abort', abort);
            reject(new Error('Thumbnail decode failed'));
        };
    }).then(() => signal.throwIfAborted());
}

// The displayed sizes of the first two, middle and last two pages give the
// document's slot shape; a page that cannot report its size is left out. A
// spread export keeps its first and last pages at single size, so the second
// and second-to-last pages outvote them for the spreads in between.
async function measureSlotAspectRatio(source: IDocumentPageSource, signal: AbortSignal) {
    const pages = [...new Set([1, 2, Math.ceil(source.pageCount / 2), source.pageCount - 1, source.pageCount])].filter((page) => page >= 1);
    const sizes = await Promise.all(
        pages.map(async (page) => {
            try {
                return await source.getPageMetrics(page, signal);
            } catch {
                return null;
            }
        }),
    );
    return resolveDocumentThumbnailAspectRatio(sizes.filter((size) => size !== null));
}

function addRange(target: Set<number>, range: IDocumentThumbnailVirtualRange, pageCount: number) {
    for (let page = Math.max(1, range.startPage); page <= Math.min(pageCount, range.endPage); page += 1) {
        target.add(page);
    }
}

export const useDocumentThumbnailController = (options: IUseDocumentThumbnailControllerOptions) => {
    const states = shallowReactive(new Map<number, IDocumentThumbnailCommittedState>());
    const layoutRevision = ref(0);
    const viewportRevision = ref(0);
    const isVisible = ref(false);
    const cssWidth = ref(MIN_CSS_WIDTH);
    let slotShapeRequest: AbortController | null = null;
    let deferredSlotShapeSource: IDocumentPageSource | null = null;
    let measuredSlotShapeSource: IDocumentPageSource | null = null;
    let deferredSlotShapeFrame: number | null = null;
    const isLowTier = () => getPerformanceProfile().tier === 'low';
    const resolveOverscan = () => resolveThumbnailOverscanMetrics(isLowTier());
    const outputScale = ref(resolveThumbnailOutputScale(window.devicePixelRatio));
    const viewportWritePort = createDocumentViewportWritePort();
    const itemChromeHeight = ref(DEFAULT_DOCUMENT_THUMBNAIL_ITEM_CHROME_HEIGHT);
    // Where a row's frame sits inside its slot, measured with the column width.
    const slotFrameInset = shallowRef({
        x: 0,
        y: 0,
    });
    /** Pages whose thumbnail failed RENDER_ATTEMPT_LIMIT times at the demanded width. */
    const renderErrors = shallowReactive(new Set<number>());
    /** Attempt bookkeeping; every page in renderErrors also has an entry here. */
    const renderFailures = new Map<number, IRenderFailure>();
    const layout = new DocumentThumbnailLayout({
        itemChromeHeight: itemChromeHeight.value,
        pageCount: 0,
        renderWidth: MIN_CSS_WIDTH,
    });
    interface ICachedRailStyleMetrics {
        readonly containerVerticalInset: number;
        readonly containerHorizontalInset: number;
        readonly thumbnailHorizontalInset: number;
        readonly itemChromeHeight: number;
        readonly minimumRowHeight: number;
        readonly hasMeasuredItem: boolean;
        readonly itemMetricsKey: unknown;
        readonly uiScale: string;
    }

    interface IThumbnailViewportSnapshot {
        readonly scrollTop: number;
        readonly clientHeight: number;
        readonly segmentIndex: number;
    }

    interface IThumbnailContentBox {
        readonly contentWidth: number;
        readonly contentHeight: number;
    }

    let scheduledFrame: number | null = null;
    let followSyncFrame: number | null = null;
    let scrollSettleWaitController: AbortController | null = null;
    let cooldownExpiryTimer: ReturnType<typeof setTimeout> | null = null;
    let cachedStyleMetrics: ICachedRailStyleMetrics | null = null;
    let rootPaddingTop = 0;
    let hasMeasuredRenderedItem = false;
    let measuredItemMetricsKey: unknown = Symbol('unmeasured');
    let lastManualInteractionAtMs = 0;
    let manualInteractionMainPage: number | null = null;
    let lastProgrammaticScrollAtMs = 0;
    let lastKnownAnchor: IDocumentThumbnailScrollAnchor | null = null;
    let dragResizeAnchor: IDocumentThumbnailScrollAnchor | null = null;
    let lastFollowedPage: number | null = null;
    let forceNextFollow = false;
    let pendingScrollAnchorState: {
        scrollTop: number;
        clientHeight: number;
        segmentIndex: number;
    } | null = null;
    let viewportSnapshot: IThumbnailViewportSnapshot | null = null;
    const activeScrollSegmentIndex = ref(0);
    let lastObservedScrollTop = 0;
    let cachedViewportHeight = 0;
    let pendingPlacementCount = 0;
    let mounted = false;

    function recordViewportSnapshot(scrollTop: number, clientHeight: number, segmentIndex = activeScrollSegmentIndex.value) {
        viewportSnapshot =
            clientHeight > 0
                ? {
                      scrollTop,
                      clientHeight,
                      segmentIndex,
                  }
                : null;
    }

    function clearViewportSnapshot() {
        viewportSnapshot = null;
    }

    function setActiveScrollSegment(index: number) {
        const segmentCount = layout.getScrollSegmentCount();
        const nextIndex = segmentCount === 0 ? 0 : Math.min(segmentCount - 1, Math.max(0, Math.trunc(index)));
        if (nextIndex === activeScrollSegmentIndex.value) {
            return false;
        }
        clearViewportSnapshot();
        activeScrollSegmentIndex.value = nextIndex;
        viewportRevision.value += 1;
        return true;
    }

    function getActiveScrollSegment() {
        return layout.getScrollSegment(activeScrollSegmentIndex.value);
    }

    function getActiveSegmentLayout() {
        const segmentIndex = activeScrollSegmentIndex.value;
        return {
            getPageHeight: (page: number) => layout.getPageHeight(page),
            getPageTop: (page: number) => layout.getPageTopInScrollSegment(page, segmentIndex),
        };
    }

    function getActiveScrollViewport(root: HTMLElement) {
        return {
            clientHeight: root.clientHeight,
            scrollHeight: getActiveScrollSegment().height,
            scrollTop: root.scrollTop,
        };
    }

    function captureDomAnchor(root: HTMLElement) {
        const rootRect = root.getBoundingClientRect();
        const centerY = rootRect.top + rootRect.height / 2;
        const items = Array.from(root.querySelectorAll<HTMLElement>('[data-thumbnail-page]'))
            .map((element) => ({
                element,
                rect: element.getBoundingClientRect(),
            }))
            .filter(({ rect }) => Math.min(rect.bottom, rootRect.bottom) - Math.max(rect.top, rootRect.top) > 0);
        const measured = items.find(({ rect }) => rect.top <= centerY && rect.bottom >= centerY) ?? items[0];
        const page = Number(measured?.element.dataset.thumbnailPage);
        if (!measured || !Number.isSafeInteger(page) || page < 1) {
            return null;
        }
        const itemRect = measured.rect;
        return {
            page,
            ratio: itemRect.height > 0 ? Math.max(0, Math.min(1, (centerY - itemRect.top) / itemRect.height)) : 0,
        };
    }

    // A resize keeps the anchor it started with until its placement on release.
    function resolveModelAnchorAtOffset(
        scrollTop: number,
        clientHeight: number,
        segmentIndex: number,
        inset = 0,
    ): IDocumentThumbnailScrollAnchor | null {
        if (scrollTop < 1 && segmentIndex === 0) {
            return {
                page: 1,
                ratio: 0,
            };
        }
        const centerOffset = Math.max(0, scrollTop + clientHeight / 2 - inset);
        const modelPage = layout.resolvePageAtScrollOffsetInSegment(centerOffset, segmentIndex);
        return modelPage === null
            ? null
            : {
                  page: modelPage,
                  ratio: Math.max(
                      0,
                      Math.min(
                          1,
                          (centerOffset - layout.getPageTopInScrollSegment(modelPage, segmentIndex)) / layout.getPageHeight(modelPage),
                      ),
                  ),
              };
    }

    function resolvePendingScrollAnchor(root: HTMLElement | null) {
        if (pendingScrollAnchorState === null) {
            return null;
        }
        const inset = root ? Number.parseFloat(getComputedStyle(root).paddingTop) || 0 : 0;
        const pendingAnchor = resolveModelAnchorAtOffset(
            pendingScrollAnchorState.scrollTop,
            pendingScrollAnchorState.clientHeight,
            pendingScrollAnchorState.segmentIndex,
            inset,
        );
        pendingScrollAnchorState = null;
        return pendingAnchor;
    }

    function updateAnchorFromRecordedViewport() {
        const root = options.scrollRoot.value;
        if (!root || pendingPlacementCount > 0 || options.isResizing.value) {
            return lastKnownAnchor;
        }
        const recordedScrollTop = pendingScrollAnchorState?.scrollTop ?? lastObservedScrollTop;
        const recordedClientHeight = pendingScrollAnchorState?.clientHeight ?? cachedViewportHeight;
        const recordedSegmentIndex = pendingScrollAnchorState?.segmentIndex ?? activeScrollSegmentIndex.value;
        pendingScrollAnchorState = null;
        if (recordedClientHeight <= 0) {
            return readCurrentAnchor();
        }
        if (recordedScrollTop < 1 && recordedSegmentIndex === 0) {
            lastKnownAnchor = {
                page: 1,
                ratio: 0,
            };
            return lastKnownAnchor;
        }
        const modelAnchor = resolveModelAnchorAtOffset(recordedScrollTop, recordedClientHeight, recordedSegmentIndex, rootPaddingTop);
        if (modelAnchor) {
            lastKnownAnchor = modelAnchor;
            return modelAnchor;
        }
        return lastKnownAnchor;
    }

    function readCurrentAnchor(allowWhileResizing = false) {
        const root = options.scrollRoot.value;
        if (!root || root.clientHeight <= 0 || pendingPlacementCount > 0 || (options.isResizing.value && !allowWhileResizing)) {
            return lastKnownAnchor;
        }
        pendingScrollAnchorState = null;
        const scrollTop = root.scrollTop;
        const clientHeight = root.clientHeight;
        lastObservedScrollTop = scrollTop;
        cachedViewportHeight = clientHeight;
        recordViewportSnapshot(scrollTop, clientHeight);
        // A rail at its top stays there when rows above the centre change height.
        if (scrollTop < 1 && activeScrollSegmentIndex.value === 0) {
            lastKnownAnchor = {
                page: 1,
                ratio: 0,
            };
            return lastKnownAnchor;
        }
        const modelAnchor = resolveModelAnchorAtOffset(scrollTop, clientHeight, activeScrollSegmentIndex.value, rootPaddingTop);
        const anchor = modelAnchor ?? captureDomAnchor(root);
        if (anchor) {
            lastKnownAnchor = anchor;
        }
        return anchor ?? lastKnownAnchor;
    }

    function resolvePlacementPage(target: TDocumentThumbnailPlacementTarget) {
        const page = 'anchor' in target ? target.anchor.page : 'revealPage' in target ? target.revealPage : 1;
        return Math.min(Math.max(1, options.source.value?.pageCount ?? 1), Math.max(1, Math.trunc(page)));
    }

    function resolvePlacementTop(target: TDocumentThumbnailPlacementTarget, root: HTMLElement, reason: string) {
        if ('segmentIndex' in target) {
            return target.top;
        }
        const page = resolvePlacementPage(target);
        if ('revealPage' in target) {
            return resolveDocumentThumbnailRevealScrollTop(
                getActiveScrollViewport(root),
                resolveDocumentThumbnailPageBounds(page, getActiveSegmentLayout()),
            );
        }
        // Relocation and source replacement preserve the DOM anchor, including
        // the track's inset. Geometry changes retain their existing layout policy.
        const inset =
            reason === 'thumbnail-relocation' || reason === 'thumbnail-source'
                ? Number.parseFloat(getComputedStyle(root).paddingTop) || 0
                : 0;
        const pageTop = layout.getPageTopInScrollSegment(page, activeScrollSegmentIndex.value) + inset;
        return Math.min(
            Math.max(0, getActiveScrollSegment().height - root.clientHeight),
            Math.max(0, pageTop + layout.getPageHeight(page) * target.anchor.ratio - root.clientHeight / 2),
        );
    }

    /**
     * The rail's one programmatic placement. The caller has installed the
     * layout for its change; this installs the target's segment, awaits Vue's
     * patch of that track, resolves the target against the patched geometry
     * and writes once through the rail's write port. A newer placement or user
     * input supersedes it, and without a connected, sized root it does not
     * write: the root's registration places the rail when it appears.
     */
    async function place(target: TDocumentThumbnailPlacementTarget, reason: string) {
        const intent = viewportWritePort.beginIntent(reason);
        pendingPlacementCount += 1;
        try {
            if ('anchor' in target) {
                lastKnownAnchor = target.anchor;
            }
            setActiveScrollSegment(
                'segmentIndex' in target ? target.segmentIndex : layout.getScrollSegmentIndexForPage(resolvePlacementPage(target)),
            );
            viewportRevision.value += 1;
            await nextTick();
            const root = options.scrollRoot.value;
            if (!root?.isConnected || root.clientHeight <= 0) {
                return null;
            }
            const top = resolvePlacementTop(target, root, reason);
            if (top === null || Math.abs(root.scrollTop - top) < 1) {
                if ('revealPage' in target && lastKnownAnchor === null) {
                    lastKnownAnchor = resolveModelAnchorAtOffset(
                        root.scrollTop,
                        root.clientHeight,
                        activeScrollSegmentIndex.value,
                        rootPaddingTop,
                    );
                }
                return {
                    applied: root.scrollTop,
                    clamped: false,
                };
            }
            lastProgrammaticScrollAtMs = Date.now();
            if (
                !viewportWritePort.apply(root, {
                    intent,
                    reason,
                    top,
                })
            ) {
                return null;
            }
            const appliedScrollTop = root.scrollTop;
            const appliedClientHeight = root.clientHeight;
            lastObservedScrollTop = appliedScrollTop;
            if (appliedClientHeight > 0) {
                cachedViewportHeight = appliedClientHeight;
            }
            recordViewportSnapshot(appliedScrollTop, appliedClientHeight);
            if ('revealPage' in target) {
                lastKnownAnchor =
                    resolveModelAnchorAtOffset(appliedScrollTop, appliedClientHeight, activeScrollSegmentIndex.value, rootPaddingTop) ??
                    lastKnownAnchor;
            }
            // Mount the placed rows in the next patch, not after the scroll event.
            viewportRevision.value += 1;
            return {
                applied: root.scrollTop,
                clamped: Math.abs(root.scrollTop - top) >= 1,
            };
        } finally {
            pendingPlacementCount = Math.max(0, pendingPlacementCount - 1);
        }
    }

    function resolvePageRevision(pageNumber: number) {
        return options.pageRevision.value?.(pageNumber) ?? '';
    }

    function clearRenderFailure(pageNumber: number) {
        renderFailures.delete(pageNumber);
        renderErrors.delete(pageNumber);
    }

    function clearRenderFailures() {
        renderFailures.clear();
        renderErrors.clear();
    }

    /** Failures only live as long as the page they belong to stays in demand. */
    function pruneRenderFailures(retainedPages: ReadonlySet<number>) {
        for (const pageNumber of [...renderFailures.keys()]) {
            if (!retainedPages.has(pageNumber)) {
                clearRenderFailure(pageNumber);
            }
        }
    }

    const scheduler = createDocumentThumbnailScheduler({
        maxConcurrency: getPerformanceProfile().thumbnailBaseConcurrency,
        onError(_error, demand) {
            const previous = renderFailures.get(demand.pageNumber);
            // Attempts only accumulate across the same request: a width change in
            // flight is a new request, not another failure of the previous one.
            const attempts = previous?.widthPx === demand.widthPx ? previous.attempts + 1 : 1;
            renderFailures.set(demand.pageNumber, {
                attempts,
                widthPx: demand.widthPx,
            });
            if (attempts < RENDER_ATTEMPT_LIMIT) {
                return;
            }
            renderErrors.add(demand.pageNumber);
            // Reconcile from inside the failure: the scheduler re-queues this page
            // as soon as this callback returns, so the demand has to be gone by
            // then or the exhausted page would keep retrying in a tight loop.
            reconcileDemand();
        },
        onStateChange(pageNumber, state) {
            if (state) {
                states.set(pageNumber, state);
                clearRenderFailure(pageNumber);
            } else {
                states.delete(pageNumber);
            }
        },
        prepareSurface,
        async render(request) {
            const source = options.source.value;
            const provider = source?.thumbnailProvider;
            if (!source || !provider) {
                throw new Error('Thumbnail provider is unavailable');
            }
            return provider.renderThumbnail(request);
        },
    });

    function ensureStaticStyleMetrics(root: HTMLElement): ICachedRailStyleMetrics {
        const item = root.querySelector<HTMLElement>('.document-thumbnail-list__item');
        const currentMetricsKey = options.itemMetricsKey.value;
        const uiScale = root.ownerDocument.documentElement.style.getPropertyValue('--app-ui-scale');
        if (
            cachedStyleMetrics !== null &&
            cachedStyleMetrics.itemMetricsKey === currentMetricsKey &&
            cachedStyleMetrics.uiScale === uiScale &&
            (cachedStyleMetrics.hasMeasuredItem || item === null)
        ) {
            return cachedStyleMetrics;
        }
        const rootStyle = getComputedStyle(root);
        const itemStyle = item ? getComputedStyle(item) : null;
        const { containerHorizontalInset, thumbnailHorizontalInset } = resolveThumbnailHorizontalInsetsFromStyles(rootStyle, itemStyle);
        const nextRootPaddingTop = Number.parseFloat(rootStyle.paddingTop) || 0;
        const measuredChromeHeight = item ? measureItemChromeHeight(item) : null;
        const nextChromeHeight = measuredChromeHeight ?? cachedStyleMetrics?.itemChromeHeight ?? itemChromeHeight.value;
        if (item) {
            hasMeasuredRenderedItem = true;
            measuredItemMetricsKey = currentMetricsKey;
            const frame = item.querySelector<HTMLElement>('[data-document-thumbnail-frame]')?.getBoundingClientRect();
            if (frame) {
                const row = item.getBoundingClientRect();
                const inlineStart =
                    options.inlineLabels && itemStyle?.direction === 'rtl' ? row.right - frame.right : frame.left - row.left;
                const scale = outputScale.value;
                const x = Math.round(inlineStart * scale) / scale;
                const y = Math.round((frame.top - row.top) * scale) / scale;
                if (x !== slotFrameInset.value.x || y !== slotFrameInset.value.y) {
                    slotFrameInset.value = { x, y };
                }
            }
        }
        rootPaddingTop = nextRootPaddingTop;
        cachedStyleMetrics = {
            containerVerticalInset: nextRootPaddingTop + (Number.parseFloat(rootStyle.paddingBottom) || 0),
            containerHorizontalInset,
            thumbnailHorizontalInset,
            itemChromeHeight: nextChromeHeight,
            minimumRowHeight: options.inlineLabels && itemStyle ? Number.parseFloat(itemStyle.minHeight) || 0 : 0,
            hasMeasuredItem: Boolean(item),
            itemMetricsKey: currentMetricsKey,
            uiScale,
        };
        return cachedStyleMetrics;
    }

    function measureCssWidth(root: HTMLElement, metrics: ICachedRailStyleMetrics, aspectRatio: number, observed?: IThumbnailContentBox) {
        const width = observed?.contentWidth ?? root.clientWidth - metrics.containerHorizontalInset;
        if (width <= 0) {
            return null;
        }
        const available = width - metrics.thumbnailHorizontalInset;
        if (!options.inlineLabels) {
            return Math.max(MIN_CSS_WIDTH, Math.floor(available));
        }
        // A wide, short reader rail still needs to show a whole page row
        // after the selection actions open. Size the slot and stride together.
        const height = observed?.contentHeight ?? root.clientHeight - metrics.containerVerticalInset;
        const widthForHeight = (Math.max(height, metrics.minimumRowHeight) - metrics.itemChromeHeight) / aspectRatio;
        return Math.max(1, Math.floor(Math.min(available * INLINE_FRAME_SHARE, widthForHeight)));
    }

    function measureItemChromeHeight(item: HTMLElement) {
        const label = item.querySelector<HTMLElement>('[data-document-thumbnail-label]');
        if (!label) {
            return null;
        }

        return resolveThumbnailItemChromeHeightFromStyles({
            labelHeight: options.inlineLabels ? 0 : label.getBoundingClientRect().height,
            thumbnailStyle: getComputedStyle(item),
        });
    }

    function updateLayoutGeometry(
        nextWidth: number,
        nextItemChromeHeight: number,
        nextAspectRatio = layout.slotAspectRatio,
        keepAnchor = true,
        anchorOverride?: IDocumentThumbnailScrollAnchor | null,
    ) {
        if (nextWidth === cssWidth.value && nextItemChromeHeight === itemChromeHeight.value && nextAspectRatio === layout.slotAspectRatio) {
            return false;
        }
        const anchor = anchorOverride !== undefined ? anchorOverride : readCurrentAnchor();
        cssWidth.value = nextWidth;
        itemChromeHeight.value = nextItemChromeHeight;
        layout.reset({
            aspectRatio: nextAspectRatio,
            itemChromeHeight: nextItemChromeHeight,
            minimumRowHeight: cachedStyleMetrics?.minimumRowHeight ?? 0,
            pageCount: options.source.value?.pageCount ?? 0,
            renderWidth: nextWidth,
        });
        layoutRevision.value += 1;
        if (keepAnchor && anchor) {
            void place({ anchor }, options.isResizing.value ? 'thumbnail-resize' : 'thumbnail-geometry');
        }
        return true;
    }

    function measureViewport(observed?: IThumbnailContentBox) {
        const root = options.scrollRoot.value;
        const measuredClientWidth = observed?.contentWidth ?? root?.clientWidth ?? 0;
        const measuredClientHeight = observed?.contentHeight ?? root?.clientHeight ?? 0;
        if (measuredClientHeight > 0) {
            cachedViewportHeight = measuredClientHeight;
        } else if (!root) {
            cachedViewportHeight = 0;
        }
        const nextVisible = Boolean(root && measuredClientWidth > 0 && measuredClientHeight > 0);
        // A hidden inactive PDF tab reports zero box size under `display: none`.
        // Keep its mounted rows and measured width so switching back paints the
        // retained thumbnail canvases on the first frame without a placeholder flash.
        if (!nextVisible && !options.isActive.value && options.source.value?.kind !== 'djvu') {
            return;
        }
        const wasVisible = isVisible.value;
        isVisible.value = nextVisible;
        outputScale.value = resolveThumbnailOutputScale(window.devicePixelRatio);
        let geometryChanged = false;
        if (root && nextVisible) {
            const metrics = ensureStaticStyleMetrics(root);
            const measuredWidth = measureCssWidth(root, metrics, layout.slotAspectRatio, observed);
            if (measuredWidth !== null) {
                geometryChanged = updateLayoutGeometry(
                    measuredWidth,
                    metrics.itemChromeHeight,
                    layout.slotAspectRatio,
                    true,
                    options.isResizing.value ? dragResizeAnchor : undefined,
                );
            }
        }
        if (!nextVisible || nextVisible !== wasVisible || geometryChanged) {
            clearViewportSnapshot();
        }
        if (!options.isResizing.value && !geometryChanged) {
            readCurrentAnchor();
        }
        viewportRevision.value += 1;
    }

    function resolveRange(overscanPx: number, snapshot?: { readonly scrollTop: number; readonly clientHeight: number }) {
        const root = options.scrollRoot.value;
        if (!root || !isVisible.value) {
            return {
                startPage: 0,
                endPage: -1,
            };
        }
        const scrollTop = snapshot?.scrollTop ?? root.scrollTop;
        const clientHeight = snapshot?.clientHeight ?? root.clientHeight;
        return layout.resolveVirtualRangeInScrollSegment(scrollTop, clientHeight, overscanPx, activeScrollSegmentIndex.value);
    }

    function buildDemand() {
        const source = options.source.value;
        const root = options.scrollRoot.value;
        if (!source?.thumbnailProvider || !root || !isVisible.value || !options.isActive.value) {
            return [];
        }
        const demandViewportSnapshot = {
            scrollTop: root.scrollTop,
            clientHeight: root.clientHeight,
        };
        lastObservedScrollTop = demandViewportSnapshot.scrollTop;
        if (demandViewportSnapshot.clientHeight > 0) {
            cachedViewportHeight = demandViewportSnapshot.clientHeight;
        }
        recordViewportSnapshot(demandViewportSnapshot.scrollTop, demandViewportSnapshot.clientHeight);
        const visibleRange = resolveRange(0, demandViewportSnapshot);
        const retainedRange = resolveRange(resolveOverscan().renderOverscanPx, demandViewportSnapshot);
        const visiblePages = new Set<number>();
        const retainedPages = new Set<number>();
        addRange(visiblePages, visibleRange, source.pageCount);
        addRange(retainedPages, retainedRange, source.pageCount);
        const centerPage = (visibleRange.startPage + visibleRange.endPage) / 2;
        const widthPx = resolveThumbnailRasterWidth(cssWidth.value * outputScale.value);
        pruneRenderFailures(retainedPages);
        const demand: IDocumentThumbnailDemand[] = [];
        for (const pageNumber of retainedPages) {
            if (renderErrors.has(pageNumber)) {
                continue;
            }
            const visible = visiblePages.has(pageNumber);
            demand.push({
                distance: Math.abs(pageNumber - centerPage),
                pageNumber,
                priority: visible ? 'visible' : 'thumbnail',
                rank: visible ? 0 : 1,
                revision: resolvePageRevision(pageNumber),
                widthPx,
            });
        }
        return demand;
    }

    function reconcileDemand() {
        scheduler.reconcile(buildDemand());
    }

    function cancelScrollSettleWait() {
        scrollSettleWaitController?.abort();
        scrollSettleWaitController = null;
    }

    function cancelCooldownTimer() {
        if (cooldownExpiryTimer !== null) {
            clearTimeout(cooldownExpiryTimer);
            cooldownExpiryTimer = null;
        }
    }

    function refresh() {
        scheduledFrame = null;
        measureViewport();
        if (options.isResizing.value) {
            return;
        }
        // Defer thumbnail rasterization while the main document viewport is actively
        // scrolling so 100% of IPC/CPU/GPU budget goes to visible page paint.
        // Geometry and current-page follow stay live; manual rail interaction bypasses this wait.
        if (documentViewportScrollActivity.isMotionActive() && !isAutoFollowSuppressed()) {
            if (!scrollSettleWaitController) {
                const controller = new AbortController();
                scrollSettleWaitController = controller;
                const finish = (settled: boolean) => {
                    if (scrollSettleWaitController === controller) {
                        scrollSettleWaitController = null;
                        if (settled && mounted) {
                            scheduleRefresh();
                        }
                    }
                };
                void documentViewportScrollActivity.waitUntilSettled(null, controller.signal).then(
                    () => finish(true),
                    () => finish(false),
                );
            }
            return;
        }
        cancelScrollSettleWait();
        reconcileDemand();
    }

    /**
     * Drops a surfaced render error and asks the scheduler for that page again.
     * Errors otherwise clear on a successful render, on a source replacement, or
     * when the page leaves the retained window, so scrolling away and back also
     * gives a broken page a fresh run.
     */
    function retryRender(pageNumber: number) {
        if (!renderErrors.has(pageNumber)) {
            return;
        }
        clearRenderFailure(pageNumber);
        reconcileDemand();
    }

    function scheduleRefresh() {
        if (!mounted || scheduledFrame !== null) {
            return;
        }
        scheduledFrame = requestAnimationFrame(refresh);
    }

    function isRecentProgrammaticScroll() {
        return Date.now() - lastProgrammaticScrollAtMs < DOCUMENT_THUMBNAIL_PROGRAMMATIC_SCROLL_GUARD_MS;
    }

    function transitionScrollSegment(root: HTMLElement) {
        const transition = layout.resolveScrollSegmentTransition(
            root.scrollTop,
            lastObservedScrollTop,
            root.clientHeight,
            activeScrollSegmentIndex.value,
        );
        if (!transition) {
            lastObservedScrollTop = root.scrollTop;
            return false;
        }

        lastProgrammaticScrollAtMs = Date.now();
        void place(
            {
                segmentIndex: transition.segmentIndex,
                top: transition.scrollTop,
            },
            'thumbnail-segment',
        ).then(scheduleRefresh);
        return true;
    }

    function handleScroll() {
        const root = options.scrollRoot.value;
        const authoredScroll = root !== null && viewportWritePort.consumeAuthorityScroll(root);
        const recentProgrammaticScroll = authoredScroll || isRecentProgrammaticScroll();
        if (root !== null && !recentProgrammaticScroll) {
            transitionScrollSegment(root);
        }
        if (root !== null) {
            const currentScrollTop = root.scrollTop;
            const currentClientHeight = root.clientHeight;
            lastObservedScrollTop = currentScrollTop;
            if (currentClientHeight > 0) {
                cachedViewportHeight = currentClientHeight;
            }
            recordViewportSnapshot(currentScrollTop, currentClientHeight);
            if (!options.isResizing.value) {
                pendingScrollAnchorState =
                    currentClientHeight > 0
                        ? {
                              scrollTop: currentScrollTop,
                              clientHeight: currentClientHeight,
                              segmentIndex: activeScrollSegmentIndex.value,
                          }
                        : null;
            }
        } else if (!options.isResizing.value) {
            pendingScrollAnchorState = null;
        }
        viewportRevision.value += 1;
        scheduleRefresh();
    }

    function markManualInteraction() {
        lastManualInteractionAtMs = Date.now();
        manualInteractionMainPage = options.currentPage.value;
        lastFollowedPage = null;
        cancelCooldownTimer();
        cooldownExpiryTimer = setTimeout(() => {
            cooldownExpiryTimer = null;
            if (!mounted) {
                return;
            }
            if (options.currentPage.value !== manualInteractionMainPage) {
                scheduleFollowSync();
            }
        }, DOCUMENT_THUMBNAIL_AUTO_FOLLOW_COOLDOWN_MS);
    }

    function handleTouchStart() {
        markManualInteraction();
    }

    function handleKeyDown(event: KeyboardEvent) {
        if (MANUAL_SCROLL_KEYS.has(event.key)) {
            markManualInteraction();
        }
    }

    function scheduleFollowSync(force = false) {
        if (force) {
            forceNextFollow = true;
        }
        if (!mounted || followSyncFrame !== null) {
            return;
        }
        followSyncFrame = requestAnimationFrame(() => {
            followSyncFrame = null;
            void syncFollow();
        });
    }

    async function syncFollow() {
        const source = options.source.value;
        if (!mounted || !source || !options.isActive.value || !isVisible.value || options.isResizing.value) {
            return;
        }
        const shouldForce = forceNextFollow;
        if (!shouldForce && isAutoFollowSuppressed()) {
            return;
        }
        const targetPage = Math.min(source.pageCount, Math.max(1, options.currentPage.value));
        if (!shouldForce && targetPage === lastFollowedPage) {
            return;
        }
        forceNextFollow = false;
        const placement = await revealPage(targetPage, { force: shouldForce });
        if (!mounted || options.isResizing.value) {
            return;
        }
        if (placement !== null) {
            lastFollowedPage = targetPage;
            viewportRevision.value += 1;
            scheduleRefresh();
        }
    }

    function handlePointerDown() {
        markManualInteraction();
        viewportWritePort.fenceCommandAgainstLiveGesture();
        const root = options.scrollRoot.value;
        const intent = viewportWritePort.beginIntent('thumbnail-press');
        if (root) {
            clearViewportSnapshot();
            viewportWritePort.apply(root, {
                intent,
                reason: 'thumbnail-press',
                top: root.scrollTop,
            });
        }
    }

    function handleWheel(event: WheelEvent) {
        const root = options.scrollRoot.value;
        if (!root) {
            return;
        }
        const interaction = resolveDocumentWheelInteraction(event, root);
        const owner = observeDocumentViewportWheelInteraction(viewportWritePort, interaction, root);
        if (owner === 'command-residue') {
            return;
        }
        markManualInteraction();
    }

    function isAutoFollowSuppressed() {
        return Date.now() - lastManualInteractionAtMs < DOCUMENT_THUMBNAIL_AUTO_FOLLOW_COOLDOWN_MS;
    }

    function revealPage(pageNumber: number, optionsOverride: { force?: boolean } = {}) {
        const source = options.source.value;
        const root = options.scrollRoot.value;
        if (!source || !root || !options.isActive.value || root.clientHeight <= 0 || (!optionsOverride.force && isAutoFollowSuppressed())) {
            return Promise.resolve(null);
        }
        return place({ revealPage: Math.min(source.pageCount, Math.max(1, pageNumber)) }, 'thumbnail-reveal');
    }

    /** Drag auto-scroll: the drag owner decides the offset, the rail's port writes it. */
    function scrollToRequestedOffset(top: number) {
        const root = options.scrollRoot.value;
        if (!root) {
            return;
        }
        markManualInteraction();
        clearViewportSnapshot();
        viewportWritePort.apply(root, {
            intent: viewportWritePort.beginIntent('thumbnail-drag-scroll'),
            reason: 'thumbnail-drag-scroll',
            top,
        });
    }

    function cancelDeferredSlotShapeSampling() {
        if (deferredSlotShapeFrame !== null) {
            cancelAnimationFrame(deferredSlotShapeFrame);
            deferredSlotShapeFrame = null;
        }
        deferredSlotShapeSource = null;
    }

    // The slot shape follows the document's pages and is measured again for
    // every source, a reload after page operations included; until then the
    // previous shape stands. A new shape moves the rows once, by one rule: a
    // current page the user can see stays in view, otherwise their place in
    // the rail is kept, and a resize in progress keeps its own anchor.
    function runSlotShapeMeasurement(source: IDocumentPageSource) {
        slotShapeRequest?.abort();
        slotShapeRequest = null;
        const request = new AbortController();
        slotShapeRequest = request;
        void measureSlotAspectRatio(source, request.signal).then((aspectRatio) => {
            if (request.signal.aborted) {
                return;
            }
            measuredSlotShapeSource = source;
            if (aspectRatio === layout.slotAspectRatio) {
                return;
            }
            const root = options.scrollRoot.value;
            const page = Math.min(source.pageCount, Math.max(1, options.currentPage.value));
            const viewport = root ? getActiveScrollViewport(root) : null;
            const bounds = resolveDocumentThumbnailPageBounds(page, getActiveSegmentLayout());
            const followPage =
                !options.isResizing.value &&
                viewport !== null &&
                bounds.bottom > viewport.scrollTop &&
                bounds.top < viewport.scrollTop + viewport.clientHeight;
            const width =
                root && options.inlineLabels && isVisible.value ? measureCssWidth(root, ensureStaticStyleMetrics(root), aspectRatio) : null;
            updateLayoutGeometry(width ?? cssWidth.value, itemChromeHeight.value, aspectRatio, !followPage);
            scheduleRefresh();
            if (followPage) {
                void revealPage(page, { force: true });
            }
        });
    }

    function measureSlotShape(source: IDocumentPageSource | null) {
        slotShapeRequest?.abort();
        slotShapeRequest = null;
        cancelDeferredSlotShapeSampling();
        if (!source) {
            measuredSlotShapeSource = null;
            return;
        }
        if (measuredSlotShapeSource === source) {
            return;
        }
        if (!options.isActive.value) {
            deferredSlotShapeSource = source;
            return;
        }
        if (!isLowTier() || source.pageCount <= 2) {
            runSlotShapeMeasurement(source);
            return;
        }
        if (options.deferSlotShapeSampling?.value) {
            deferredSlotShapeSource = source;
            return;
        }
        deferredSlotShapeSource = source;
        deferredSlotShapeFrame = requestAnimationFrame(() => {
            deferredSlotShapeFrame = null;
            if (
                deferredSlotShapeSource !== source ||
                options.source.value !== source ||
                !options.isActive.value ||
                options.deferSlotShapeSampling?.value
            ) {
                return;
            }
            deferredSlotShapeSource = null;
            runSlotShapeMeasurement(source);
        });
    }

    const virtualItems = computed<IDocumentThumbnailVirtualItem[]>(() => {
        void layoutRevision.value;
        void viewportRevision.value;
        const source = options.source.value;
        if (!source || !isVisible.value) {
            return [];
        }
        const pages = new Set<number>();
        const rangeSnapshot =
            viewportSnapshot !== null && viewportSnapshot.segmentIndex === activeScrollSegmentIndex.value ? viewportSnapshot : undefined;
        addRange(pages, resolveRange(resolveOverscan().virtualOverscanPx, rangeSnapshot), source.pageCount);
        const currentPage = Math.min(source.pageCount, Math.max(1, options.currentPage.value));
        for (
            let page = Math.max(getActiveScrollSegment().startPage, currentPage - CURRENT_NEIGHBOR_COUNT);
            page <= Math.min(getActiveScrollSegment().endPage, currentPage + CURRENT_NEIGHBOR_COUNT);
            page += 1
        ) {
            pages.add(page);
        }
        return [...pages]
            .sort((left, right) => left - right)
            .map((pageNumber) => ({
                aspectRatio: String(1 / layout.slotAspectRatio),
                height: layout.getPageHeight(pageNumber),
                pageNumber,
                top: layout.getPageTopInScrollSegment(pageNumber, activeScrollSegmentIndex.value),
            }));
    });

    const contentHeight = computed(() => {
        void layoutRevision.value;
        return `${String(getActiveScrollSegment().height)}px`;
    });

    /**
     * Native momentum scrolls the rail on the compositor faster than it can
     * raster the rows, and an unrastered area shows the bare rail. The slot
     * pattern lies beneath the rows and moves by whole slots on the
     * compositor, so it covers the viewport and lines up with the rows. A
     * slot of slack on each side absorbs a step drawn a frame late. Its
     * travel stays inside the content, so it never adds scroll range.
     */
    const slotPatternStyle = computed(() => {
        void layoutRevision.value;
        void viewportRevision.value;
        const root = options.scrollRoot.value;
        if (!root || !isVisible.value || options.isResizing.value) {
            return null;
        }
        const stride = layout.stride;
        const frameHeight = cssWidth.value * layout.slotAspectRatio;
        const frameTop = options.inlineLabels ? (layout.getPageHeight(1) - frameHeight) / 2 : slotFrameInset.value.y;
        const clientHeight = cachedViewportHeight > 0 ? cachedViewportHeight : root.clientHeight;
        const cover = clientHeight + 3 * stride;
        const steps = Math.floor((getActiveScrollSegment().height - cover + stride) / stride);
        return steps < 1
            ? null
            : {
                  '--document-thumbnail-slot-cover': `${String(cover)}px`,
                  '--document-thumbnail-slot-height': `${String(frameHeight)}px`,
                  '--document-thumbnail-slot-steps': String(steps),
                  '--document-thumbnail-slot-stride': `${String(stride)}px`,
                  '--document-thumbnail-slot-width': `${String(cssWidth.value)}px`,
                  '--document-thumbnail-slot-x': `${String(slotFrameInset.value.x)}px`,
                  '--document-thumbnail-slot-y': `${String(frameTop)}px`,
              };
    });

    watch(
        [() => virtualItems.value.map((item) => item.pageNumber).join(','), options.itemMetricsKey],
        () => {
            if (hasMeasuredRenderedItem && measuredItemMetricsKey === options.itemMetricsKey.value) {
                updateAnchorFromRecordedViewport();
                return;
            }
            measureViewport();
            scheduleRefresh();
        },
        { flush: 'post' },
    );

    watch(
        options.source,
        async (source, previous, onCleanup) => {
            let cancelled = false;
            onCleanup(() => {
                cancelled = true;
            });
            measureSlotShape(source);
            const previousPageAt = previous?.sourcePageAt;
            const nextPageAt = source?.sourcePageAt;
            const isSameProjection =
                Boolean(previousPageAt && nextPageAt) &&
                source?.sourceIdentity !== undefined &&
                source.sourceIdentity === previous?.sourceIdentity &&
                source.documentRef === previous?.documentRef;
            // With page revisions, a reloaded source of the same document keeps
            // the rows and their thumbnails; pages re-render as keys change.
            if (
                !isSameProjection &&
                options.pageRevision.value &&
                source &&
                previous &&
                source.documentRef === previous.documentRef &&
                source.pageCount === previous.pageCount
            ) {
                clearRenderFailures();
                scheduleRefresh();
                return;
            }
            // A same-document source keeps the reader's place in the rail (remapped
            // by source page across projections, or by page number otherwise).
            const pendingAnchor = resolvePendingScrollAnchor(options.scrollRoot.value);
            if (pendingAnchor && !options.isResizing.value) {
                lastKnownAnchor = pendingAnchor;
            }
            let keptAnchor = source && previous?.documentRef === source.documentRef ? lastKnownAnchor : null;
            lastManualInteractionAtMs = 0;
            if (isSameProjection && source && previousPageAt && nextPageAt) {
                const nextRowBySourcePage = new Map<number, number>();
                for (let row = 1; row <= source.pageCount; row += 1) {
                    nextRowBySourcePage.set(nextPageAt(row), row);
                }
                const nextRow = (row: number) => nextRowBySourcePage.get(previousPageAt(row)) ?? null;
                const anchorRow = lastKnownAnchor ? nextRow(lastKnownAnchor.page) : null;
                keptAnchor = lastKnownAnchor && anchorRow !== null ? { page: anchorRow, ratio: lastKnownAnchor.ratio } : null;
                scheduler.rebind(nextRow);
            } else {
                scheduler.reset();
                states.clear();
            }
            clearRenderFailures();
            lastKnownAnchor = null;
            dragResizeAnchor = null;
            lastFollowedPage = null;
            manualInteractionMainPage = null;
            cancelCooldownTimer();
            layout.reset({
                itemChromeHeight: itemChromeHeight.value,
                pageCount: source?.pageCount ?? 0,
                renderWidth: cssWidth.value,
            });
            activeScrollSegmentIndex.value = source
                ? layout.getScrollSegmentIndexForPage(keptAnchor?.page ?? options.currentPage.value)
                : 0;
            lastObservedScrollTop = 0;
            clearViewportSnapshot();
            layoutRevision.value += 1;
            await nextTick();
            if (cancelled || !mounted) {
                return;
            }
            measureViewport();
            await (keptAnchor ? place({ anchor: keptAnchor }, 'thumbnail-source') : revealPage(options.currentPage.value, { force: true }));
            if (cancelled || !mounted) {
                return;
            }
            readCurrentAnchor();
            scheduleRefresh();
        },
        { immediate: true },
    );
    // A changed page revision replaces its pixels without changing row geometry.
    // While the rail is hidden, release stale pages immediately so returning to
    // the rail never exposes pixels from a deleted annotation or prior page state.
    watch(options.pageRevision, () => {
        if (!options.isActive.value) {
            const stalePages: number[] = [];
            for (const [pageNumber, state] of states) {
                if (state.revision !== resolvePageRevision(pageNumber)) {
                    stalePages.push(pageNumber);
                }
            }
            if (stalePages.length > 0) {
                scheduler.releasePages(stalePages);
            }
            return;
        }
        scheduleRefresh();
    });
    watch(options.currentPage, () => {
        scheduleFollowSync();
    });
    watch(options.isActive, async (active, _previous, onCleanup) => {
        let cancelled = false;
        onCleanup(() => {
            cancelled = true;
        });
        if (!active) {
            slotShapeRequest?.abort();
            slotShapeRequest = null;
            if (deferredSlotShapeFrame !== null) {
                cancelAnimationFrame(deferredSlotShapeFrame);
                deferredSlotShapeFrame = null;
            }
            if (options.source.value && measuredSlotShapeSource !== options.source.value) {
                deferredSlotShapeSource = options.source.value;
            }
            if (options.source.value?.kind === 'djvu') {
                scheduler.reset();
            } else {
                scheduler.reconcile([]);
            }
            return;
        }
        if (deferredSlotShapeSource !== null && deferredSlotShapeSource === options.source.value) {
            measureSlotShape(deferredSlotShapeSource);
        }
        await nextTick();
        if (cancelled || !mounted) {
            return;
        }
        measureViewport();
        scheduleFollowSync(true);
        scheduleRefresh();
    });
    watch(options.isResizing, (resizing) => {
        if (resizing) {
            dragResizeAnchor = lastKnownAnchor ?? readCurrentAnchor(true) ?? { page: 1, ratio: 0 };
            if (scheduledFrame !== null) {
                cancelAnimationFrame(scheduledFrame);
                scheduledFrame = null;
            }
            cancelScrollSettleWait();
            return;
        }
        dragResizeAnchor = null;
        scheduleRefresh();
        if (options.currentPage.value !== lastFollowedPage) {
            scheduleFollowSync();
        }
    });
    watch(
        options.scrollRoot,
        (root, previous) => {
            clearViewportSnapshot();
            if (previous) {
                railAnchorPlacements.delete(previous);
            }
            if (root) {
                railAnchorPlacements.set(root, () => {
                    const pendingAnchor = resolvePendingScrollAnchor(root);
                    if (pendingAnchor && !options.isResizing.value) {
                        lastKnownAnchor = pendingAnchor;
                    }
                    return lastKnownAnchor ? place({ anchor: lastKnownAnchor }, 'thumbnail-relocation') : Promise.resolve(null);
                });
            }
        },
        { immediate: true },
    );

    useEventListener('resize', scheduleRefresh);
    const unsubscribeWheelScrollSequence = getHostCapability().onWheelScrollSequenceChange((boundary) => {
        viewportWritePort.observeWheelScrollSequence(boundary);
    });
    useResizeObserver(options.scrollRoot, (entries) => {
        const entry = entries[0];
        const rawBox = entry?.contentBoxSize;
        const box = Array.isArray(rawBox) ? rawBox[0] : rawBox;
        const observed =
            box && Number.isFinite(box.inlineSize) && Number.isFinite(box.blockSize)
                ? {
                      contentWidth: box.inlineSize,
                      contentHeight: box.blockSize,
                  }
                : undefined;
        const wasVisible = isVisible.value;
        measureViewport(observed);
        if (!wasVisible && isVisible.value && options.isActive.value) {
            scheduleFollowSync(true);
        }
        if (!options.isResizing.value) {
            scheduleRefresh();
        }
    });
    onMounted(() => {
        mounted = true;
        measureViewport();
        scheduleFollowSync(true);
        scheduleRefresh();
    });
    watch(
        () => options.deferSlotShapeSampling?.value ?? false,
        (deferred) => {
            if (!deferred && deferredSlotShapeSource !== null && deferredSlotShapeSource === options.source.value) {
                measureSlotShape(deferredSlotShapeSource);
            }
        },
    );
    function cleanupPendingWork() {
        mounted = false;
        dragResizeAnchor = null;
        cancelCooldownTimer();
        if (scheduledFrame !== null) {
            cancelAnimationFrame(scheduledFrame);
            scheduledFrame = null;
        }
        if (followSyncFrame !== null) {
            cancelAnimationFrame(followSyncFrame);
            followSyncFrame = null;
        }
        cancelDeferredSlotShapeSampling();
        cancelScrollSettleWait();
    }
    onScopeDispose(cleanupPendingWork);
    onBeforeUnmount(() => {
        cleanupPendingWork();
        viewportWritePort.retire();
        slotShapeRequest?.abort();
        unsubscribeWheelScrollSequence();
        scheduler.dispose();
        states.clear();
        clearRenderFailures();
    });

    return {
        activeScrollSegmentIndex,
        contentHeight,
        cssWidth,
        handleKeyDown,
        handlePointerDown,
        handleScroll,
        handleTouchStart,
        handleWheel,
        slotPatternStyle,
        userScrollSuppressed: viewportWritePort.userScrollSuppressed,
        outputScale,
        rasterWidth: computed(() => resolveThumbnailRasterWidth(cssWidth.value * outputScale.value)),
        renderErrors: renderErrors as ReadonlySet<number>,
        retryRender,
        revealPage: (pageNumber: number) => revealPage(pageNumber, { force: true }),
        scheduleRefresh,
        scrollToRequestedOffset,
        states,
        virtualItems,
    };
};
