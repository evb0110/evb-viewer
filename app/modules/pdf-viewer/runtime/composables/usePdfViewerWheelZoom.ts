import { watch, type Ref } from 'vue';
import { tryOnScopeDispose } from '@vueuse/core';
import { clamp } from 'es-toolkit/math';
import type { IZoomStateAccess } from '@contracts/shared';
import type { IPdfSemanticAnchor } from '@app/modules/document-viewer/public';
import {
    createDocumentWheelZoomHandler,
    readDocumentViewportClientBox,
    resolveDocumentAreaZoomTarget,
    type IDocumentWheelInteraction,
    type IDocumentWheelSourceEvent,
} from '@app/modules/document-viewer/public/viewerRuntime';
import type { IClientRect } from '@app/modules/document-viewer/public/regionGeometry';
import { pdfViewportScrollActivity } from '@app/modules/pdf-viewer/runtime/composables/pdf/pdfViewportScrollActivity';

// Trackpad momentum keeps sending plain packets after a pinch ends.
const WHEEL_ZOOM_MOMENTUM_WINDOW_MS = 1400;

interface IUsePdfViewerWheelZoomOptions {
    viewerContainer: Ref<HTMLElement | null>;
    isReady: () => boolean;
    effectiveScale: Readonly<Ref<number>>;
    /** Resolves the scale of the row under the pointer before the first wheel step (F3). */
    resolveScaleAtPoint?: ((point: { x: number; y: number }) => number) | undefined;
    readZoom: () => IZoomStateAccess;
    handlePagedWheel: (event: IDocumentWheelSourceEvent, deltaPx?: number) => boolean;
    cancelPendingSearchScroll: () => void;
    previewPinch?: (interaction: IDocumentWheelInteraction) => boolean;
    markUserViewportInteraction: (scrollDeltaY?: number) => void;
    markZoomGestureActivity?: ((writeZoom?: () => void) => void) | undefined;
    captureRelayoutAnchor: (point: { x: number; y: number }) => IPdfSemanticAnchor | null;
    relayout: (change?: () => void, anchor?: IPdfSemanticAnchor | null) => void;
    isSnipActive: () => boolean;
}

/**
 * Ctrl+wheel and touch share the document zoom policy. A touch sequence
 * has an explicit end, so it can place its anchor once on release.
 */
export const usePdfViewerWheelZoom = (options: IUsePdfViewerWheelZoomOptions) => {
    let lastZoomPacketAt = Number.NEGATIVE_INFINITY;
    let stopObservingViewport: (() => void) | null = null;
    const stopContainerWatch = watch(
        options.viewerContainer,
        (container) => {
            stopObservingViewport?.();
            stopObservingViewport = container ? pdfViewportScrollActivity.observeViewport(container) : null;
        },
        { immediate: true },
    );
    const stopScaleWatch = watch(options.effectiveScale, (nextScale, previousScale) => {
        if (previousScale !== undefined && nextScale !== previousScale) {
            pdfViewportScrollActivity.markMotion(options.viewerContainer.value);
        }
    });
    tryOnScopeDispose(() => {
        stopContainerWatch();
        stopScaleWatch();
        stopObservingViewport?.();
        stopObservingViewport = null;
    });

    const readGestureZoom = (): IZoomStateAccess => {
        const zoom = options.readZoom();
        return {
            get manualScale() {
                return zoom.manualScale;
            },
            get state() {
                return zoom.state;
            },
            set(nextState) {
                if (options.markZoomGestureActivity) {
                    options.markZoomGestureActivity(() => zoom.set(nextState));
                } else {
                    zoom.set(nextState);
                }
            },
        };
    };

    // Sample the pointer row's scale before the first packet of a wheel zoom
    // gesture so zooming over a non-indicator row never starts from another
    // row's scale (F3).
    let pendingPointerScale: number | null = null;
    const wheelZoomScale = {
        get value() {
            return pendingPointerScale ?? options.effectiveScale.value;
        },
    };

    const handleWheelZoom = createDocumentWheelZoomHandler(wheelZoomScale, readGestureZoom, {
        beforeZoom: ({ event }) => {
            const container = options.viewerContainer.value;
            if (!container) {
                return;
            }
            const rect = container.getBoundingClientRect();
            options.relayout(
                undefined,
                options.captureRelayoutAnchor({
                    x: clamp(event.clientX - rect.left - (container.clientLeft || 0), 0, Math.max(container.clientWidth, 0)),
                    y: clamp(event.clientY - rect.top - (container.clientTop || 0), 0, Math.max(container.clientHeight, 0)),
                }),
            );
        },
    });

    function handleViewerWheel(interaction: IDocumentWheelInteraction) {
        const { event } = interaction;
        if (options.isSnipActive()) {
            event.preventDefault();
            return;
        }
        options.cancelPendingSearchScroll();
        if (interaction.intent === 'zoom') {
            lastZoomPacketAt = performance.now();
            pdfViewportScrollActivity.markMotion(options.viewerContainer.value);
            if (options.isReady()) {
                if (interaction.pinch && options.previewPinch?.(interaction)) {
                    handleWheelZoom.reset();
                    return;
                }
                // A pinch is the reader taking the view even at a zoom limit,
                // where it changes no scale.
                options.markUserViewportInteraction();
                // Extend an already-active raster gesture on every zoom packet
                // (including clamped packets) so it shares the wheel grace window.
                options.markZoomGestureActivity?.();
                const container = options.viewerContainer.value;
                if (container && options.resolveScaleAtPoint) {
                    const rect = container.getBoundingClientRect();
                    pendingPointerScale = options.resolveScaleAtPoint({
                        x: clamp(event.clientX - rect.left - (container.clientLeft || 0), 0, Math.max(container.clientWidth, 0)),
                        y: clamp(event.clientY - rect.top - (container.clientTop || 0), 0, Math.max(container.clientHeight, 0)),
                    });
                } else {
                    pendingPointerScale = null;
                }
                try {
                    handleWheelZoom(interaction);
                } finally {
                    pendingPointerScale = null;
                }
            } else {
                event.preventDefault();
            }
            return;
        }
        pendingPointerScale = null;
        handleWheelZoom.reset();
        if (interaction.intent === 'scroll') {
            if (performance.now() - lastZoomPacketAt <= WHEEL_ZOOM_MOMENTUM_WINDOW_MS) {
                event.preventDefault();
                return;
            }
            pdfViewportScrollActivity.markMotion(options.viewerContainer.value);
            if (options.handlePagedWheel(event, interaction.deltaPx)) {
                return;
            }
        }
        options.markUserViewportInteraction(interaction.intent === 'scroll' ? interaction.deltaPx : undefined);
    }

    /**
     * One zoom that fills the viewport with an area: the document point at the
     * area's centre is placed at the viewport's centre once the new scale has
     * laid out. It starts from the scale a wheel zoom at that point would.
     */
    function zoomToViewportRect(area: IClientRect) {
        const container = options.viewerContainer.value;
        if (!container || !options.isReady() || options.isSnipActive()) {
            return false;
        }
        const zoom = options.readZoom();
        const box = readDocumentViewportClientBox(container);
        const centre = {
            x: clamp((area.left + area.right) / 2 - box.left, 0, container.clientWidth),
            y: clamp((area.top + area.bottom) / 2 - box.top, 0, container.clientHeight),
        };
        const startZoom =
            zoom.state.kind === 'custom' ? zoom.state.scale : (options.resolveScaleAtPoint?.(centre) ?? options.effectiveScale.value);
        const target = resolveDocumentAreaZoomTarget(box, area, startZoom);
        if (!target) {
            return false;
        }
        handleWheelZoom.reset();
        options.cancelPendingSearchScroll();
        options.markUserViewportInteraction();
        pdfViewportScrollActivity.markMotion(container);
        const anchor = options.captureRelayoutAnchor(target.center);
        options.relayout(
            undefined,
            anchor && {
                ...anchor,
                viewportXFraction: 0.5,
                viewportYFraction: 0.5,
            },
        );
        zoom.set({
            kind: 'custom',
            scale: target.scale,
        });
        return true;
    }

    return { handleViewerWheel, zoomToViewportRect };
};
