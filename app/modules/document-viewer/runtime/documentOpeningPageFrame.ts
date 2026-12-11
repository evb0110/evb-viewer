import type {ComputedRef} from 'vue';
import {clamp} from 'es-toolkit/math';
import type {IPdfSemanticAnchor} from '@contracts/recentReadingView';
import {DETACHED_ZOOM_ACCESS, type IZoomStateAccess} from '@contracts/shared';
import {projectPdfPageMetricForView} from '@app/modules/document-viewer/layout/normalizePageMetrics';
import {createDocumentWheelZoomHandler, type IDocumentWheelInteraction} from '@app/modules/document-viewer/input/documentWheelInteraction';
import {createPageNavigationRequest} from '@app/modules/document-viewer/navigation/documentNavigationRequest';
import type {
    IDocumentOpenSurfacePageGeometry,
    IDocumentOpenSurfaceSession,
} from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';
import {
    resolveAnchoredViewportHeight,
    resolveDocumentPageSourceOpeningFrame,
} from '@app/modules/document-viewer/layout/resolveDocumentPageSourceOpeningFrame';
import {
    resolvePdfOpeningPageFrameStyle,
    type IDocumentOpeningPageFramePolicy,
    type IResolvedOpeningPageFrame,
} from '@app/modules/document-viewer/layout/resolvePdfOpeningPageFrame';
import {DOCUMENT_PAGE_GUTTER_PX} from '@app/modules/document-viewer/layout/documentPageGutterPx';
import {readScrollbarGutterThickness} from '@app/modules/document-viewer/layout/readScrollbarGutterThickness';

export type {IDocumentOpeningPageFramePolicy};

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
    /** Optional CSS pixel rounding step shared with mounted PDF pages (`--scale-round-y`). */
    readonly readDimensionRoundStep?: () => number | undefined;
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

function resolveOpeningPageFrameStyle(
    geometry: IDocumentOpenSurfacePageGeometry,
    viewport: {
        width: number;
        height: number;
        scrollbar?: number;
    },
    policy: IDocumentOpeningPageFramePolicy,
    anchor: IPdfSemanticAnchor | undefined,
    dimensionRoundStep: number,
): IResolvedOpeningPageFrame | null {
    if (!isDjvuDocument(geometry.documentId)) {
        return resolvePdfOpeningPageFrameStyle(geometry, viewport, policy, anchor, dimensionRoundStep);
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
                return geometry && width > 0
                    ? width / projectPdfPageMetricForView(geometry, readFramePolicy(geometry).viewRotation ?? 0).width
                    : 1;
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
            const rawStep = options.readDimensionRoundStep?.();
            const dimensionRoundStep = typeof rawStep === 'number' && Number.isFinite(rawStep) && rawStep >= 1 ? Math.floor(rawStep) : 1;
            const resolved = resolveOpeningPageFrameStyle(geometry, readViewportSize(), policy, anchor, dimensionRoundStep);
            if (resolved === null) {
                return false;
            }
            return options.openSurface.commitOpeningPageFrame(generation, {
                generation,
                ownerId,
                pageNumber: geometry.pageNumber,
                intentKey: `${policy.zoomMode}:${String(policy.zoom)}${dimensionRoundStep > 1 ? `:step=${String(dimensionRoundStep)}` : ''}${anchor ? `:${JSON.stringify(anchor)}` : ''}`,
                style: Object.freeze({...resolved.style}),
                ...(resolved.scale !== undefined ? {scale: resolved.scale} : {}),
                ...(resolved.targetRowHeight !== undefined ? {targetRowHeight: resolved.targetRowHeight} : {}),
                ...(resolved.trailingSpacerHeight !== undefined ? {trailingSpacerHeight: resolved.trailingSpacerHeight} : {}),
            });
        },
    });
}
