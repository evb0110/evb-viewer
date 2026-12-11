import type {ComputedRef} from 'vue';
import {clamp} from 'es-toolkit/math';
import type {IPdfSemanticAnchor} from '@contracts/recentReadingView';
import {
    DETACHED_ZOOM_ACCESS,
    type IZoomStateAccess,
    type TFitMode,
    type TDocumentViewMode,
    type TPdfViewRotation,
    type TZoomMode,
} from '@contracts/shared';
import {requirePageIndex, requirePageNumber} from '@contracts/pageNumbers';
import {buildPageLayoutMetrics} from '@app/modules/document-viewer/layout/buildPageLayoutMetrics';
import {
    equalizePageMetricToReferenceWidth,
    normalizePageMetrics,
    projectPdfPageMetricForView,
} from '@app/modules/document-viewer/layout/normalizePageMetrics';
import {getPageRowBoundsForViewMode} from '@app/modules/document-viewer/layout/getPageRowBoundsForViewMode';
import {resolveCurrentSpreadBaseWidth} from '@app/modules/document-viewer/layout/resolveCurrentSpreadBaseWidth';
import {resolvePdfFitWidthDimensions} from '@app/modules/document-viewer/layout/resolvePdfFitWidthDimensions';
import {
    getLayoutContentHeight,
    getLayoutPageTop,
    getLayoutRowHeight,
    resolveLayoutPhysicalScrollOrigin,
} from '@app/modules/document-viewer/layout/pdfPageLayoutMetrics';
import {
    doesPdfFitHeightReserveHorizontalScrollbar,
    doesSingleRowFitHeightOverflowWidth,
    resolveFitAvailableHeight,
    resolveFitAvailableWidth,
    resolveFitScaleForRow,
    resolvePdfFitHeightTrackOverflowSummary,
} from '@app/modules/document-viewer/layout/resolveFitLayout';
import {
    createPdfViewportGeometryFromLayout,
    getViewportGeometryRowForPage,
    resolveScrollForPageRect,
} from '@app/modules/document-viewer/layout/pdfViewportGeometry';
import {createDocumentWheelZoomHandler, type IDocumentWheelInteraction} from '@app/modules/document-viewer/input/documentWheelInteraction';
import {createPageNavigationRequest} from '@app/modules/document-viewer/navigation/documentNavigationRequest';
import {getViewColumnCount} from '@app/utils/pdfViewMode';
import {clampDocumentFitScale, clampDocumentManualZoom} from '@app/modules/document-viewer/zoomPolicy';
import type {
    IDocumentOpenSurfacePageGeometry,
    IDocumentOpenSurfaceSession,
} from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import {
    resolveAnchoredViewportHeight,
    resolveDocumentPageSourceOpeningFrame,
} from '@app/modules/document-viewer/layout/resolveDocumentPageSourceOpeningFrame';
import {DOCUMENT_PAGE_GUTTER_PX} from '@app/modules/document-viewer/layout/documentPageGutterPx';
import {readScrollbarGutterThickness} from '@app/modules/document-viewer/layout/readScrollbarGutterThickness';

export interface IDocumentOpeningPageFramePolicy {
    readonly viewRotation?: TPdfViewRotation | undefined;
    readonly equalizePageWidths?: boolean | undefined;
    readonly fitMode: TFitMode;
    readonly viewMode: TDocumentViewMode;
    readonly zoom: number;
    readonly zoomMode: TZoomMode;
    readonly continuousScroll: boolean;
}

/** The opening skeleton as the viewport draws it: the page the open presents, at its size and place. */
export interface IDocumentOpeningPageShell {
    readonly generation: number;
    readonly height: number;
    readonly id: string;
    readonly ownerId: string;
    readonly pageNumber: number;
    readonly style: Readonly<Record<string, string>>;
}

export interface IDocumentOpeningPageFrame {
    /** Null until the open knows its page's shape, and again once the open is done. */
    readonly shell: ComputedRef<IDocumentOpeningPageShell | null>;
    prepareOpeningPageFrame(generation: number): boolean;
    /** The reader's wheel zoom of the opening view, before any page is shown. */
    zoomOpeningShell(interaction: IDocumentWheelInteraction): void;
}

interface ICreateDocumentOpeningPageFrameOptions {
    /** The viewer runtime's instance, which keeps shell ids unique across panes. */
    readonly instanceId: string;
    readonly openSurface: IDocumentOpenSurfaceSession;
    readonly readLayoutRevision?: () => number;
    readonly readPolicy: () => IDocumentOpeningPageFramePolicy;
    readonly readViewportSize: () => {
        width: number;
        height: number;
    };
    readonly readViewport?: () => HTMLElement | null;
    /** The view's zoom owner, which the opening view's wheel zoom writes. */
    readonly readZoom?: () => IZoomStateAccess;
}

// The viewport keeps a stable scrollbar gutter: a page wider than the
// viewport adds a horizontal bar of that thickness, which the viewer's
// viewport height excludes.
function readScrollbar(viewport: HTMLElement | null | undefined) {
    return viewport ? readScrollbarGutterThickness(viewport) : 0;
}

let nextOpeningPageFrameId = 0;

export function resolveDocumentOpeningPageShellId(chassisInstanceId: string, generation: number) {
    return `${chassisInstanceId}-opening-page-shell-${String(generation)}`;
}

function isDjvuDocument(documentId: string) {
    return /\.djvu?$/iu.test(documentId);
}

interface IResolvedOpeningPageFrame {
    readonly style: Readonly<Record<string, string>>;
    readonly scale?: number | undefined;
    readonly targetRowHeight?: number | undefined;
    readonly trailingSpacerHeight?: number | undefined;
}

function resolveProjectedOpeningPageWidth(geometry: IDocumentOpenSurfacePageGeometry, policy: IDocumentOpeningPageFramePolicy): number {
    const viewRotation = policy.viewRotation ?? 0;
    const sourceShown = projectPdfPageMetricForView(geometry, viewRotation);
    if (!policy.equalizePageWidths || isDjvuDocument(geometry.documentId)) {
        return sourceShown.width;
    }
    let referenceWidth = sourceShown.width;
    if (geometry.pages && geometry.pages.length === geometry.pageCount) {
        for (const page of geometry.pages) {
            const turned = page.rotation === 90 || page.rotation === 270;
            const projected = projectPdfPageMetricForView(
                {
                    width: (turned ? page.heightPoints : page.widthPoints) * page.userUnit,
                    height: (turned ? page.widthPoints : page.heightPoints) * page.userUnit,
                    rotation: page.rotation,
                    userUnit: page.userUnit,
                },
                viewRotation,
            );
            referenceWidth = Math.max(referenceWidth, projected.width);
        }
    } else {
        referenceWidth = Math.max(
            referenceWidth,
            projectPdfPageMetricForView(
                {
                    width: geometry.widestPageWidth ?? geometry.width,
                    height: geometry.tallestPageHeight ?? geometry.height,
                },
                viewRotation,
            ).width,
        );
    }
    return equalizePageMetricToReferenceWidth(sourceShown, referenceWidth).width;
}

function resolvePdfOpeningPageFrameStyle(
    geometry: IDocumentOpenSurfacePageGeometry,
    viewport: {
        width: number;
        height: number;
        scrollbar?: number;
    },
    policy: IDocumentOpeningPageFramePolicy,
    anchor: IPdfSemanticAnchor | undefined,
): IResolvedOpeningPageFrame | null {
    const pageMargin = DOCUMENT_PAGE_GUTTER_PX;
    if (
        !Number.isFinite(viewport.width) ||
        !Number.isFinite(viewport.height) ||
        viewport.width <= pageMargin * 2 ||
        viewport.height <= pageMargin * 2
    ) {
        return null;
    }
    const columns = getViewColumnCount(policy.viewMode, geometry.pageCount);
    // The page as the view shows it: a quarter-turned view swaps its sides.
    const viewRotation = policy.viewRotation ?? 0;
    const sourceShown = projectPdfPageMetricForView(geometry, viewRotation);
    // Continuous Fit Width uses one scale for the whole document, set by its
    // widest page as the view shows it (ADR 0006), so the skeleton matches
    // PDF.js's first layout: a quarter-turned view's widest is its tallest.
    const suppliedDocumentMaxWidth = Math.max(
        sourceShown.width,
        projectPdfPageMetricForView(
            {
                width: geometry.widestPageWidth ?? geometry.width,
                height: geometry.tallestPageHeight ?? geometry.height,
            },
            viewRotation,
        ).width,
    );
    const shown = policy.equalizePageWidths ? equalizePageMetricToReferenceWidth(sourceShown, suppliedDocumentMaxWidth) : sourceShown;
    const fitWidthBase = policy.continuousScroll ? Math.max(shown.width, suppliedDocumentMaxWidth) : shown.width;
    const reserveFallbackFitHeightScrollbar =
        policy.zoomMode === 'fit-height' &&
        (viewport.scrollbar ?? 0) > 0 &&
        doesSingleRowFitHeightOverflowWidth({
            rowWidth: shown.width * columns,
            rowHeight: shown.height,
            columns,
            rawWidth: viewport.width,
            unobstructedRawHeight: viewport.height,
            gutter: pageMargin,
        });
    const fallbackFitHeightRawHeight = reserveFallbackFitHeightScrollbar
        ? Math.max(pageMargin * 2 + 1, viewport.height - (viewport.scrollbar ?? 0))
        : viewport.height;
    const availableHeight = resolveFitAvailableHeight(fallbackFitHeightRawHeight, pageMargin);
    const availableWidth = resolveFitAvailableWidth(viewport.width, columns, pageMargin);
    const scale = resolveFitScaleForRow({
        zoomMode: policy.zoomMode,
        manualZoom: policy.zoom,
        availableWidth,
        availableHeight,
        rowWidth: fitWidthBase * columns,
        rowHeight: shown.height,
    });
    const placed = geometry.pages ? placeOnPageLayout(geometry, geometry.pages, policy, anchor, viewport) : null;
    const width = placed?.width ?? shown.width * scale;
    const height = placed?.height ?? shown.height * scale;
    if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
        return null;
    }
    return {
        style: Object.freeze({
            width: `${String(width)}px`,
            height: `${String(height)}px`,
            ...(placed
                ? {
                      top: `${String(placed.top)}px`,
                      left: `${String(placed.left)}px`,
                  }
                : {}),
        }),
        scale: placed?.scale ?? scale,
        ...(policy.zoomMode === 'fit-height' && policy.continuousScroll
            ? {targetRowHeight: placed?.targetRowHeight ?? availableHeight}
            : {}),
        ...(placed?.trailingSpacerHeight !== undefined ? {trailingSpacerHeight: placed.trailingSpacerHeight} : {}),
    };
}

/**
 * Places the opening page where the viewer will: the document's exact pages
 * laid out as the viewer lays them out (view rotation, rows, spreads), and
 * the open's point placed in that layout. Continuous scroll lays out every
 * row; paged mode shows the page's spread alone. Without every page's shape
 * there is no exact place, and the page keeps the top-centred default.
 */
function placeOnPageLayout(
    geometry: IDocumentOpenSurfacePageGeometry,
    pages: NonNullable<IDocumentOpenSurfacePageGeometry['pages']>,
    policy: IDocumentOpeningPageFramePolicy,
    anchor: IPdfSemanticAnchor | undefined,
    viewport: {
        width: number;
        height: number;
        scrollbar?: number;
    },
) {
    if (pages.length !== geometry.pageCount) {
        return null;
    }
    const gutter = DOCUMENT_PAGE_GUTTER_PX;
    const page = requirePageNumber(geometry.pageNumber);
    const metrics = normalizePageMetrics({
        pageMetrics: pages.map((page) => {
            const turned = page.rotation === 90 || page.rotation === 270;
            return {
                width: (turned ? page.heightPoints : page.widthPoints) * page.userUnit,
                height: (turned ? page.widthPoints : page.heightPoints) * page.userUnit,
                rotation: page.rotation,
                userUnit: page.userUnit,
            };
        }),
        totalPages: geometry.pageCount,
        fallbackWidth: null,
        fallbackHeight: null,
        viewRotation: policy.viewRotation ?? 0,
        equalizeWidths: policy.equalizePageWidths === true,
    });
    // The viewer's scale: a custom zoom, or the fit of the pages as turned.
    const row = getPageRowBoundsForViewMode({
        pageNumber: page,
        viewMode: policy.viewMode,
        totalPages: geometry.pageCount,
    });
    const rowHeight = Math.max(...metrics.slice(row.start - 1, row.end).map((metric) => metric.height));
    const currentSpreadBaseWidth = resolveCurrentSpreadBaseWidth(metrics, policy.viewMode, geometry.pageCount, page) ?? rowHeight;
    const fitWidth = resolvePdfFitWidthDimensions({
        metrics,
        rawSize: viewport.width,
        page,
        currentWidth: currentSpreadBaseWidth,
        viewMode: policy.viewMode,
        totalPages: geometry.pageCount,
        continuousScroll: policy.continuousScroll,
    });
    const isPerRowFitHeight = policy.zoomMode === 'fit-height' && policy.continuousScroll;
    const unobstructedAvailableHeight = resolveFitAvailableHeight(viewport.height, gutter);
    let reservedFitHeightScrollbar = false;
    let fitHeightRawHeight = viewport.height;
    if (policy.zoomMode === 'fit-height' && (viewport.scrollbar ?? 0) > 0) {
        const shouldReserve = policy.continuousScroll
            ? doesPdfFitHeightReserveHorizontalScrollbar(
                  resolvePdfFitHeightTrackOverflowSummary({
                      metrics,
                      viewMode: policy.viewMode,
                      totalPages: geometry.pageCount,
                      rawWidth: viewport.width,
                      gutter,
                  }),
                  unobstructedAvailableHeight,
              )
            : doesSingleRowFitHeightOverflowWidth({
                  rowWidth: currentSpreadBaseWidth,
                  rowHeight,
                  columns: row.end - row.start + 1,
                  rawWidth: viewport.width,
                  unobstructedRawHeight: viewport.height,
                  gutter,
              });
        if (shouldReserve) {
            reservedFitHeightScrollbar = true;
            fitHeightRawHeight = Math.max(gutter * 2 + 1, viewport.height - (viewport.scrollbar ?? 0));
        }
    }
    const availableFitHeight = resolveFitAvailableHeight(fitHeightRawHeight, gutter);
    const scale =
        policy.zoomMode === 'custom'
            ? clampDocumentManualZoom(policy.zoom)
            : clampDocumentFitScale(
                  policy.zoomMode === 'fit-height' ? availableFitHeight / rowHeight : fitWidth.availableSize / fitWidth.baseDimension,
              );
    const layout = buildPageLayoutMetrics({
        pageMetrics: metrics,
        totalPages: geometry.pageCount,
        viewMode: policy.viewMode,
        scale,
        ...(isPerRowFitHeight
            ? {
                  rowScaleMode: 'fit-height' as const,
                  targetRowHeight: availableFitHeight,
              }
            : {}),
        gap: gutter,
        paddingTop: gutter,
        paddingBottom: gutter,
    });
    if (!layout) {
        return null;
    }
    // The viewport session places its first origin the same way.
    const origin = policy.continuousScroll
        ? resolveLayoutPhysicalScrollOrigin(layout, getLayoutPageTop(layout, requirePageIndex(page - 1)) ?? 0, viewport.height, 0)
        : 0;
    const laidOut = createPdfViewportGeometryFromLayout(
        layout,
        {
            width: viewport.width,
            height: viewport.height,
            paddingInline: gutter,
        },
        0,
        origin,
    );
    const rect = laidOut.pageRects[page - 1];
    const laidOutRow = getViewportGeometryRowForPage(laidOut, page);
    if (!rect || !laidOutRow) {
        return null;
    }
    // Paged mode's content is the page's spread alone, from the top inset.
    const pagedRowLeft = Math.max(gutter, (viewport.width - laidOutRow.rect.width) / 2);
    const placedPage = policy.continuousScroll
        ? {
              ...rect,
              top: rect.top - origin,
          }
        : {
              ...rect,
              left: pagedRowLeft + (rect.left - laidOutRow.rect.left),
              top: rect.top - laidOutRow.rect.top + gutter,
          };
    const contentWidth = policy.continuousScroll ? laidOut.contentWidth : Math.max(viewport.width, laidOutRow.rect.width + gutter * 2);
    // A content wider than the viewport (or a reserved Fit Height overflow bar)
    // brings a horizontal scrollbar, which the viewer's viewport height excludes.
    // The browser compares whole pixels: its scroll width is the content width rounded.
    const viewportHeight =
        reservedFitHeightScrollbar || Math.round(contentWidth) > viewport.width
            ? viewport.height - (viewport.scrollbar ?? 0)
            : viewport.height;
    const content = policy.continuousScroll
        ? {
              width: contentWidth,
              height: Math.max(viewportHeight, laidOut.physicalScrollHeight),
          }
        : {
              width: contentWidth,
              height: laidOutRow.rect.height + gutter * 2,
          };
    const scroll = resolveScrollForPageRect(
        placedPage,
        anchor ?? {
            page: geometry.pageNumber,
            pageXFraction: 0.5,
            pageYFraction: 0,
            viewportXFraction: 0.5,
            viewportYFraction: 0,
            affinity: 'start',
        },
        {
            width: viewport.width,
            height: viewportHeight,
        },
        content,
        gutter,
    );
    let trailingSpacerHeight: number | undefined;
    if (policy.continuousScroll) {
        const openingRowIndex = layout.base.pageRowIndices[page - 1] ?? -1;
        if (openingRowIndex >= 0 && openingRowIndex < layout.base.rowHeights.length - 1) {
            const rowTop = getLayoutPageTop(layout, requirePageIndex(page - 1)) ?? 0;
            const openingRowHeight = getLayoutRowHeight(layout, openingRowIndex);
            const segmentHeight = laidOut.physicalScrollHeight;
            const fullTrailing = Math.max(0, getLayoutContentHeight(layout) - gutter - (rowTop + openingRowHeight) - gutter);
            const segmentTrailing = Math.max(0, segmentHeight - (rowTop - origin + openingRowHeight));
            trailingSpacerHeight = Math.min(fullTrailing, segmentTrailing);
        }
    }
    return {
        top: placedPage.top - scroll.top,
        left: placedPage.left - scroll.left,
        width: rect.width,
        height: rect.height,
        scale,
        ...(isPerRowFitHeight ? {targetRowHeight: availableFitHeight} : {}),
        ...(trailingSpacerHeight !== undefined ? {trailingSpacerHeight} : {}),
    };
}

function resolveOpeningPageFrameStyle(
    geometry: IDocumentOpenSurfacePageGeometry,
    viewport: {
        width: number;
        height: number;
        scrollbar?: number;
    },
    policy: IDocumentOpeningPageFramePolicy,
    anchor: IPdfSemanticAnchor | undefined,
): IResolvedOpeningPageFrame | null {
    if (!isDjvuDocument(geometry.documentId)) {
        return resolvePdfOpeningPageFrameStyle(geometry, viewport, policy, anchor);
    }
    const resolved = resolveDocumentPageSourceOpeningFrame({
        anchor,
        continuousScroll: policy.continuousScroll,
        geometry,
        viewport,
        zoom: policy.zoom,
        zoomMode: policy.zoomMode,
    });
    return resolved ? {style: resolved.style} : null;
}

const PREPARABLE_PHASES: ReadonlySet<string> = new Set(['pending', 'geometry-committed', 'canvas-committed', 'viewport-committed']);

export function createDocumentOpeningPageFrame(options: ICreateDocumentOpeningPageFrameOptions): IDocumentOpeningPageFrame {
    const ownerId = `document-viewer-runtime:${String(++nextOpeningPageFrameId)}`;
    // An open that starts where its reader left it shows that view.
    function readFramePolicy(geometry: IDocumentOpenSurfacePageGeometry): IDocumentOpeningPageFramePolicy {
        const reading = geometry.readingView;
        return reading
            ? {
                  ...options.readPolicy(),
                  zoom: reading.zoom,
                  zoomMode: reading.zoomMode,
                  viewMode: reading.viewMode,
                  continuousScroll: reading.continuousScroll,
                  viewRotation: reading.viewRotation,
              }
            : options.readPolicy();
    }
    const readViewportSize = () => ({
        ...options.readViewportSize(),
        scrollbar: readScrollbar(options.readViewport?.()),
    });
    // The opening skeleton appears only once the page's shape is known. Until
    // then the viewport shows its own background: a placeholder of a guessed
    // shape would change shape again when the geometry arrives.
    const shell = computed<IDocumentOpeningPageShell | null>(() => {
        const snapshot = options.openSurface.snapshot.value;
        const frame = snapshot.openingPageFrame;
        if (!PREPARABLE_PHASES.has(snapshot.phase) || (frame?.generation !== undefined && frame.generation !== snapshot.generation)) {
            return null;
        }
        // The page the open presents, which a restore or a navigation during the
        // open can set before the viewport has shown any page.
        const openingPage = options.openSurface.viewportSession.value.requestedPage;
        const style = frame?.pageNumber === openingPage ? frame.style : null;
        if (style === null) {
            return null;
        }
        // The prepared frame holds a positive, finite page size.
        const liveWidth = Number.parseFloat(style.width!);
        const liveHeight = Number.parseFloat(style.height!);
        const margin = DOCUMENT_PAGE_GUTTER_PX;
        return {
            generation: snapshot.generation,
            height: liveHeight,
            id: resolveDocumentOpeningPageShellId(options.instanceId, snapshot.generation),
            ownerId: frame?.ownerId ?? 'chassis-provisional',
            pageNumber: openingPage,
            // A frame placed at its reader's point keeps that place.
            style: {
                top: `${String(margin)}px`,
                left: `max(${String(margin)}px, calc(50% - ${String(liveWidth / 2)}px))`,
                ...style,
            },
        };
    });
    const readShell = () => document.getElementById(shell.value?.id ?? '');
    // The reader's zoom of the opening view starts from the scale shown and
    // keeps the page point under the pointer: the open's restore navigation
    // then places that point, and the frame follows both.
    const zoomOpeningShell = createDocumentWheelZoomHandler(
        {
            get value() {
                // The shell's scale: its explicit box scale when prepared, else
                // its width over the page's projected width as the view shows it.
                const snapshot = options.openSurface.snapshot.value;
                const frame = snapshot.openingPageFrame;
                const requestedPage = options.openSurface.viewportSession.value.requestedPage;
                if (
                    frame &&
                    frame.generation === snapshot.generation &&
                    frame.pageNumber === requestedPage &&
                    typeof frame.scale === 'number' &&
                    Number.isFinite(frame.scale) &&
                    frame.scale > 0
                ) {
                    return frame.scale;
                }
                const geometry = snapshot.openingPageGeometry;
                const width = readShell()?.getBoundingClientRect().width ?? 0;
                if (!geometry || width <= 0) {
                    return 1;
                }
                const projectedWidth = resolveProjectedOpeningPageWidth(geometry, readFramePolicy(geometry));
                return projectedWidth > 0 ? width / projectedWidth : 1;
            },
        },
        options.readZoom ?? (() => DETACHED_ZOOM_ACCESS),
        {
            beforeZoom: ({event}) => {
                const shellRect = readShell()?.getBoundingClientRect();
                const viewport = options.readViewport?.();
                const page = options.openSurface.viewportSession.value.requestedPage;
                if (!shellRect?.width || !shellRect.height || !viewport || page === null) {
                    return;
                }
                const viewportRect = viewport.getBoundingClientRect();
                const size = readViewportSize();
                options.openSurface.navigate(
                    createPageNavigationRequest(page, 'restore', {
                        page,
                        pageXFraction: clamp((event.clientX - shellRect.left) / shellRect.width, 0, 1),
                        pageYFraction: clamp((event.clientY - shellRect.top) / shellRect.height, 0, 1),
                        viewportXFraction: clamp((event.clientX - viewportRect.left - viewport.clientLeft) / size.width, 0, 1),
                        viewportYFraction: clamp(
                            (event.clientY - viewportRect.top - viewport.clientTop) / resolveAnchoredViewportHeight(shellRect.width, size),
                            0,
                            1,
                        ),
                        affinity: 'center',
                    }),
                );
            },
        },
    );

    return Object.freeze({
        shell,
        zoomOpeningShell,
        prepareOpeningPageFrame(generation: number) {
            const snapshot = options.openSurface.snapshot.value;
            const geometry = snapshot.openingPageGeometry;
            // A frame is prepared for the page the open requests, once its shape is known.
            if (
                snapshot.generation !== generation ||
                geometry === null ||
                !PREPARABLE_PHASES.has(snapshot.phase) ||
                !snapshot.identity?.documentId ||
                geometry.pageNumber !== options.openSurface.viewportSession.value.requestedPage ||
                (snapshot.openingPageFrame !== null && snapshot.openingPageFrame.ownerId !== ownerId)
            ) {
                return false;
            }
            // Read the revision only as a reactive invalidation signal.
            options.readLayoutRevision?.();
            const policy = readFramePolicy(geometry);
            // The open's restore navigation carries the point its page is placed at.
            const target = options.openSurface.navigationTicket.value?.request.target;
            const anchor = target?.kind === 'page' ? target.anchor : undefined;
            const resolved = resolveOpeningPageFrameStyle(geometry, readViewportSize(), policy, anchor);
            if (resolved === null) {
                return false;
            }
            return options.openSurface.commitOpeningPageFrame(generation, {
                generation,
                ownerId,
                pageNumber: geometry.pageNumber,
                intentKey: `${policy.zoomMode}:${String(policy.zoom)}${anchor ? `:${JSON.stringify(anchor)}` : ''}`,
                style: Object.freeze({...resolved.style}),
                ...(resolved.scale !== undefined ? {scale: resolved.scale} : {}),
                ...(resolved.targetRowHeight !== undefined ? {targetRowHeight: resolved.targetRowHeight} : {}),
                ...(resolved.trailingSpacerHeight !== undefined ? {trailingSpacerHeight: resolved.trailingSpacerHeight} : {}),
            });
        },
    });
}
