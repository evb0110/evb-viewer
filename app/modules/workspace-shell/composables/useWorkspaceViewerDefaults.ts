import type { Ref } from 'vue';
import { clampPdfManualZoom } from '@app/modules/pdf-viewer/public/viewerState';
import type { TPdfSource } from '@app/types/pdfUi';
import type { ISettingsData, TPdfViewMode, TPdfViewRotation, TPdfZoomState } from '@contracts/shared';
import type { IAnnotationSettings } from '@app/types/annotations';
import type { IWorkspaceCheckpointTab } from '@contracts/workspaceCheckpoint';
import type { IDocumentViewerExpose } from '@app/modules/pdf-viewer/public/viewerTypes';
import { getPageRowBoundsForViewMode, resolveWholePageRowFit } from '@app/modules/document-viewer/public/layout';
import { stepDocumentZoom } from '@app/modules/document-viewer/public/zoom';
import type { TPageNumber } from '@contracts/pageNumbers';

type TSavedView = Pick<IWorkspaceCheckpointTab, 'zoom' | 'zoomMode' | 'continuousScroll' | 'viewMode' | 'viewRotation'>;

interface IUseWorkspaceViewerDefaultsOptions {
    appSettings: Ref<ISettingsData>;
    annotationSettings: Ref<IAnnotationSettings>;
    viewMode: Ref<TPdfViewMode>;
    continuousScroll: Ref<boolean>;
    /** The view's requested zoom and its one write path. */
    zoomState: Readonly<Ref<TPdfZoomState>>;
    setZoomState: (state: TPdfZoomState) => void;
    /** The last manual scale, kept through a fit. */
    zoom: Readonly<Ref<number>>;
    effectiveZoom: Readonly<Ref<number>>;
    pdfSrc: Ref<TPdfSource | null>;
    documentSourceKey?: Ref<unknown>;
    preserveInitialStateForFirstSource?: boolean | undefined;
    /** The view's viewer, told when the reader zooms, as a scroll tells it. */
    documentViewerRef?: Ref<Pick<IDocumentViewerExpose, 'observeReaderCommand'> | null>;
    viewRotation: Ref<TPdfViewRotation>;
}

// A saved view of nulls: applied, it keeps every setting as shown.
const KEEP_SHOWN_VIEW: TSavedView = {
    zoom: null,
    zoomMode: null,
    continuousScroll: null,
    viewMode: null,
    viewRotation: null,
};

export const useWorkspaceViewerDefaults = (options: IUseWorkspaceViewerDefaultsOptions) => {
    function clampWorkspaceZoomLevel(level: number) {
        return clampPdfManualZoom(level);
    }

    // A custom zoom is the reader's requested display value; a fit mode's
    // display value is the scale the viewer computed for it.
    function resolveDisplayZoom() {
        if (options.zoomState.value.kind === 'custom') {
            return clampWorkspaceZoomLevel(options.zoomState.value.scale);
        }
        if (Number.isFinite(options.effectiveZoom.value) && options.effectiveZoom.value > 0) {
            return options.effectiveZoom.value;
        }
        return clampWorkspaceZoomLevel(options.zoom.value);
    }

    function setCustomZoomFromDisplay(displayZoom: number) {
        options.setZoomState({
            kind: 'custom',
            scale: clampWorkspaceZoomLevel(displayZoom),
        });
    }

    function applyWorkspaceViewerDefaults() {
        const defaultColor = options.appSettings.value.defaultAnnotationColor;
        options.annotationSettings.value = {
            ...options.annotationSettings.value,
            highlightColor: defaultColor,
            underlineColor: defaultColor,
            strikethroughColor: defaultColor,
            squigglyColor: defaultColor,
            inkColor: defaultColor,
            shapeColor: defaultColor,
        };

        options.viewMode.value = options.appSettings.value.defaultViewMode;
        options.continuousScroll.value = options.appSettings.value.defaultContinuousScroll;
        options.viewRotation.value = 0;

        const preset = options.appSettings.value.defaultZoomPreset;
        if (preset === 'fit-width' || preset === 'fit-height') {
            setFitMode(preset);
            return;
        }
        setCustomZoomFromDisplay(Number(preset) / 100);
    }

    // Defaults and restored views request a fit axis. The renderer computes
    // the effective scale from its page and viewport, which the toolbar
    // reads directly even when source activation yields.
    function setFitMode(zoomMode: 'fit-width' | 'fit-height') {
        options.setZoomState({
            kind: 'fit',
            axis: zoomMode === 'fit-height' ? 'height' : 'width',
        });
    }

    const defaultsSourceKey = computed(() => options.documentSourceKey?.value ?? options.pdfSrc.value);
    let shouldPreserveInitialState = options.preserveInitialStateForFirstSource === true || defaultsSourceKey.value !== null;

    // An open's reading seed, kept for the source it names (null: the next
    // source shown): when that source is shown, its view is set where the
    // source's defaults would go, through any reset between. A document
    // still on screen keeps its own view until then. With nothing shown the
    // seed is shown at once, as the opening frame shows it; the reader's
    // moves then change it as any shown view, and the source keeps it.
    // Any other shown source takes its defaults and ends the claim.
    let seededView: {
        source: unknown;
        view: TSavedView;
    } | null = null;

    watch(
        defaultsSourceKey,
        (sourceKey) => {
            const seed = seededView;
            const keepsView = shouldPreserveInitialState || (seed !== null && sourceKey === null);
            if (sourceKey !== null) {
                shouldPreserveInitialState = false;
                seededView = null;
            }
            if (seed && sourceKey !== null && (seed.source === null || sourceKey === seed.source)) {
                applyView(seed.view);
            } else if (!keepsView) {
                applyWorkspaceViewerDefaults();
            }
        },
        { immediate: true },
    );

    // A saved view (a checkpoint, a moved tab, a reading seed) set as state;
    // a null setting keeps the current one.
    function applyView(state: TSavedView) {
        options.continuousScroll.value = state.continuousScroll ?? options.continuousScroll.value;
        options.viewMode.value = state.viewMode ?? options.viewMode.value;
        options.viewRotation.value = state.viewRotation ?? options.viewRotation.value;
        if (state.zoomMode === 'fit-width' || state.zoomMode === 'fit-height') {
            setFitMode(state.zoomMode);
        } else if (state.zoom !== null || state.zoomMode === 'custom') {
            // A custom mode saved without its scale keeps the scale now shown.
            setCustomZoomFromDisplay(state.zoom ?? resolveDisplayZoom());
        }
    }

    // The reader's zoom commands (toolbar, menu, keyboard) move the view;
    // defaults and restored views set the zoom without being a move.
    function zoomAsReader(displayZoom: number) {
        options.documentViewerRef?.value?.observeReaderCommand?.();
        setCustomZoomFromDisplay(displayZoom);
    }

    function stepZoom(direction: -1 | 1) {
        const current = resolveDisplayZoom();
        const next = stepDocumentZoom(current, direction);
        // Zoom In is a reader command even at the ceiling, so a pending
        // restore yields to it. Zoom Out at the floor stays a no-op.
        if (direction === 1 || next !== current) {
            zoomAsReader(next);
        }
    }

    return {
        handleZoomIn: () => stepZoom(1),
        handleZoomOut: () => stepZoom(-1),
        handleActualSize: () => zoomAsReader(1),
        setCustomZoomFromDisplay,
        applyView,
        /**
         * The fit that shows the whole opening row, a page or a spread under
         * the default view mode, in a viewport of that size, when the
         * reader's default zoom is a fit; a default percentage stays theirs
         * (null). `pageSize` gives each page's size (null while a page is not
         * measured, which also yields null). Fit-height shows the row whole
         * when its scale, set by the row's tallest page, does not exceed
         * fit-width's, set by its pages' widths, with the gutters the viewer
         * fits with. An unknown opening fits the height, as a portrait page needs.
         */
        resolveWholePageFit: (
            opening: {
                pageNumber: TPageNumber;
                pageCount: number;
                pageSize: (pageNumber: number) => { width: number; height: number } | null;
            } | null,
            viewport: { width: number; height: number } | null,
        ): 'fit-width' | 'fit-height' | null => {
            const preset = options.appSettings.value.defaultZoomPreset;
            if (preset !== 'fit-width' && preset !== 'fit-height') {
                return null;
            }
            if (!opening || !viewport) {
                return 'fit-height';
            }
            const row = getPageRowBoundsForViewMode({
                pageNumber: opening.pageNumber,
                viewMode: options.appSettings.value.defaultViewMode,
                totalPages: opening.pageCount,
            });
            const pages = Array.from({ length: row.end - row.start + 1 }, (_, index) => opening.pageSize(row.start + index));
            if (pages.some((page) => !page)) {
                return null;
            }
            const sizes = pages.filter((page) => page !== null);
            const rowWidth = sizes.reduce((width, page) => width + page.width, 0);
            const rowHeight = Math.max(...sizes.map((page) => page.height));
            return resolveWholePageRowFit({
                viewportWidth: viewport.width,
                viewportHeight: viewport.height,
                rowWidth,
                rowHeight,
                columns: sizes.length,
            });
        },
        /**
         * Applies a seed to its current source or an empty view; otherwise
         * keeps it for the source's activation (null: whichever comes next).
         * Returns the withdrawal for when the open ends: an unshown seed is
         * dropped; a later open's seed stays.
         */
        seedViewForSource: (view: TSavedView, source: unknown) => {
            const shown = defaultsSourceKey.value === null || defaultsSourceKey.value === source;
            if (shown) {
                applyView(view);
            }
            const seed = {
                source,
                view: shown ? KEEP_SHOWN_VIEW : view,
            };
            seededView = seed;
            return () => {
                if (seededView === seed) {
                    seededView = null;
                }
            };
        },
    };
};
