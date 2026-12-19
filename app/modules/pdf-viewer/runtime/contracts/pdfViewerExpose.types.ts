import type { IPdfViewerRegionCaptureExpose } from '@app/modules/pdf-viewer/engine/pdf-region-capture/pdfRegionCaptureTypes';
import type { TPageNumber } from '@contracts/pageNumbers';

import type {
    IAnnotationCommentSummary,
    IAnnotationPropertyUpdate,
    IAnnotationMarkerRect,
    IShapeAnnotation,
    TAnnotationTool,
    TMarkupSubtype,
} from '@app/types/annotations';
import type { IPageIdentityDelta } from '@contracts/electronApiPageOps';
import type { IShapeAnnotationConstructionOptions } from '@app/types/shapeAnnotationConstructionOptions';
import type { ICropSelectionResult } from '@app/types/crop';
import type { IPdfPageMetric } from '@app/types/pdfUi';
import type { IScrollToPageOptions } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfScroll';
import type { IPdfSemanticAnchor } from '@app/modules/document-viewer/public';
import type { IClientRect } from '@app/modules/document-viewer/public/regionGeometry';
import type { TDocumentSidebarTab } from '@app/modules/document-viewer/public/sidebar';
import type { IBrowserPrintDocument } from '@app/utils/pdfPrintShared';
import type {
    IPdfViewerNativeMaterializationRequest,
    IPdfViewerSaveTransactionResult,
} from '@app/modules/pdf-viewer/runtime/save/pdfViewerSaveTransaction.types';
import type { IWorkspaceCommandSink } from '@app/types/workspaceCommand';
import type { TAnnotationCreationFailureReason } from '@app/modules/pdf-viewer/engine/annotations/annotationCreationOutcome';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IPdfReloadWaiterViewer } from '@app/modules/pdf-viewer/engine/pdf-reload-waiter/pdfReloadWaiterViewer';
import type { AnnotationEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import type {
    ICanonicalAnnotationRecovery,
    TAnnotationRecoveryDraftInput,
} from '@app/modules/pdf-viewer/annotations/domain/annotationRecovery';
export type { IPdfViewerRegionCaptureExpose } from '@app/modules/pdf-viewer/engine/pdf-region-capture/pdfRegionCaptureTypes';

export type TPdfSidebarTab = TDocumentSidebarTab;
export type TAgentTextMarkupKind = 'highlight' | 'underline' | 'strikethrough' | 'squiggly';

export interface ICreateTextMarkupFromTextOptions {
    pageNumber: TPageNumber;
    text: string;
    occurrence?: number | undefined;
    markup?: TAgentTextMarkupKind | undefined;
    caseSensitive?: boolean | undefined;
    wholeWord?: boolean | undefined;
    withNote?: boolean | undefined;
}

export interface ICreateTextMarkupFromTextResult {
    created: boolean;
    pageNumber: TPageNumber;
    requestedText: string;
    matchedText: string | null;
    occurrence: number;
    subtype: TMarkupSubtype;
    reason?: string | undefined;
    /** Machine-readable counterpart of `reason` for automation callers. */
    failureReason?: TAnnotationCreationFailureReason | undefined;
    /**
     * The canonical annotation exists but no editor is bound to it yet, so it
     * is neither a clean success nor safe to retry: retrying mints a duplicate.
     */
    pendingEditor?: boolean | undefined;
}

export interface ICreatePointNoteAnnotationOptions {
    pageNumber: TPageNumber;
    pageX: number;
    pageY: number;
    preferTextAnchor?: boolean | undefined;
}

export interface ICreatePointNoteAnnotationResult extends Pick<
    ICreateTextMarkupFromTextResult,
    'created' | 'pageNumber' | 'reason' | 'failureReason' | 'pendingEditor'
> {
    pageX: number;
    pageY: number;
}

export interface ICreateShapeAnnotationOptions extends IShapeAnnotationConstructionOptions {
    pageNumber: TPageNumber;
}

export interface ICreateShapeAnnotationResult {
    created: boolean;
    pageNumber: TPageNumber;
    shape: IAnnotationCommentSummary | null;
    reason?: string | undefined;
}

export interface IDocumentViewerExpose {
    getViewerContainer: () => HTMLElement | null;
    getCurrentPage?: () => number;
    readonly getEffectiveZoom?: () => number;
    waitForViewerLoadSettled?: () => Promise<void>;
    scrollToPage: (page: number, options?: IScrollToPageOptions) => void;
    /** The point of a page at the viewport center, as a relayout keeps it. */
    captureReadingAnchor?: () => IPdfSemanticAnchor | null;
    /**
     * Settles once the view shows its reading point in its current box, after
     * the relayout a changed box asks for. An unchanged, hidden or closed view
     * settles at once: it waits for no layout delivery that will not come.
     */
    whenLayoutPlaced?: () => Promise<void>;
    /**
     * The reader's moves of this view, PDF or DjVu alike, as the chassis's
     * viewport write port counts them: scrolls, wheels, pointer presses and
     * view commands. A new viewer counts from its own start.
     */
    getReaderInteractionEpoch?: () => number;
    /** A reader's view command (zoom, fit, view mode) counts as a move of this view. */
    observeReaderCommand?: () => void;
    /**
     * Zooms so an area of the viewport, in client coordinates, fills it, with
     * the area's centre at the viewport's centre. False when the view cannot
     * zoom now or is already at its largest scale.
     */
    zoomToViewportRect?: (area: IClientRect) => boolean;
    /** Arms one zoom-to-area drag over the document, or disarms a pending one. */
    toggleAreaZoom?: () => void;
    preparePageMutationRevisionSwap?: (input: {
        documentRevision: TDocumentRevisionToken;
        invalidatedPages: readonly number[];
        pageNumber: number;
        rotationDelta?: 90 | 180 | 270;
        /** How the mutation renumbers pages: a view keeps reading the page it was on. */
        pageIdentityDelta?: IPageIdentityDelta;
    }) => boolean | Promise<boolean>;
    beginPageRotationPreview?: (input: {
        invalidatedPages: readonly number[];
        rotationDelta: 90 | 180 | 270;
    }) => boolean | Promise<boolean>;
    cancelPageRotationPreview?: (input: { invalidatedPages: readonly number[] }) => boolean | Promise<boolean>;
}

export interface IPdfViewerCropExpose {
    startCropSelection: () => Promise<ICropSelectionResult | null>;
    cancelCropSelection: () => void;
    isCropSelecting: boolean;
}

export interface IPdfViewerSaveExpose {
    runSaveTransaction: (request: IPdfViewerNativeMaterializationRequest) => Promise<IPdfViewerSaveTransactionResult>;
    /** Read by the Electron e2e fixture cleanup, which settles editors before removing its file. */
    commitPdfEditorsForSave?: () => Promise<void>;
}

export interface IPdfViewerBrowserPrintExpose {
    renderLoadedPdfPagesForBrowserPrint?: (
        targetDocument: IBrowserPrintDocument,
        pageNumbers: TPageNumber[],
        options?: { signal?: AbortSignal },
    ) => Promise<void>;
}

export interface IPdfViewerAnnotationCommandExpose {
    hasCanonicalAnnotationChanges?: (() => boolean) | undefined;
    getAnnotationDirtyEntityCount?: (() => number) | undefined;
    hasCanonicalShapeChanges?: (() => boolean) | undefined;
    getDeletedCanonicalAnnotationIds?: (() => string[]) | undefined;
    getDeletedPersistedCanonicalAnnotationCount?: (() => number) | undefined;
    setWorkspaceCommandSink?: (sink: IWorkspaceCommandSink | null) => void;
    /** Marks the selection with the tool named, else with this viewer's tool. */
    highlightSelection: (tool?: TAnnotationTool) => Promise<boolean>;
    commentSelection: () => Promise<boolean>;
    createTextMarkupFromText: (options: ICreateTextMarkupFromTextOptions) => Promise<ICreateTextMarkupFromTextResult>;
    commentAtPoint: (pageNumber: TPageNumber, pageX: number, pageY: number, options?: { preferTextAnchor?: boolean }) => Promise<boolean>;
    createPointNoteAnnotation: (options: ICreatePointNoteAnnotationOptions) => Promise<ICreatePointNoteAnnotationResult>;
    createShapeAnnotation: (options: ICreateShapeAnnotationOptions) => Promise<ICreateShapeAnnotationResult>;
    registerAnnotationHistoryCommand?: (command: { cmd: () => void; undo: () => void }) => void;
    selectedAnnotations?: readonly AnnotationEntity[];
    selectAllAnnotations?: () => boolean;
    selectAnnotationById?: (annotationId: string) => boolean;
    focusSelectedAnnotation?: (annotationId: string) => boolean;
    /** Whether the viewer paints a page's annotations: not while a rotation re-read re-projects them. */
    paintsAnnotationPage?: (pageIndex: number) => boolean;
    editAnnotationTextBox?: (comment: IAnnotationCommentSummary) => Promise<void>;
    updateSelectedAnnotationProperties?: (updates: IAnnotationPropertyUpdate) => boolean | Promise<boolean>;
    canRotateSelectedAnnotations?: (delta: -90 | 90) => boolean;
    prepareAnnotationToolChange?: () => void | Promise<void>;
    handleAnnotationEscape?: () => boolean;
    captureCanonicalAnnotationRecovery?: (drafts?: TAnnotationRecoveryDraftInput) => ICanonicalAnnotationRecovery;
    restoreCanonicalAnnotationRecovery?: (value: unknown) => ICanonicalAnnotationRecovery;
}

export interface IPdfViewerAnnotationCommentExpose {
    focusAnnotationComment: (comment: IAnnotationCommentSummary) => Promise<void>;
    updateAnnotationComment: (comment: IAnnotationCommentSummary, text: string) => boolean | Promise<boolean>;
    moveAnnotationMarker: (comment: IAnnotationCommentSummary, rect: IAnnotationMarkerRect) => boolean;
    deleteAnnotationComment: (comment: IAnnotationCommentSummary) => Promise<boolean>;
    /** Remove a reopened editor and tombstone its canonical entity in one history transaction. */
    deleteReopenedEditorAnnotation?: (comment: IAnnotationCommentSummary) => Promise<boolean>;
    deleteEmbeddedAnnotationDeferred?: (comment: IAnnotationCommentSummary) => boolean;
    updateTextMarkupAnnotationColor?: (comment: IAnnotationCommentSummary, color: string) => boolean;
}

export interface IPdfViewerShapeExpose {
    getAllShapes: () => IShapeAnnotation[];
    getDeletedEmbeddedShapeAnnotationIds: () => string[];
    getDeletedEmbeddedShapeStableKeys?: () => string[];
    /** Deletes the view's selected annotations (the Delete key outside the editor layer). */
    deleteSelectedShape: () => void;
    hasShapes: boolean;
}

export interface IPdfViewerImagePlacementExpose {
    startImagePlacement: (
        file: File,
        options?: {
            pageNumber?: TPageNumber | null;
            pageX?: number | null;
            pageY?: number | null;
            appAnnotationId?: string;
            stableKey?: string;
            annotationId?: string | null;
        },
    ) => Promise<boolean>;
}

export interface IPdfViewerExpose
    extends
        IDocumentViewerExpose,
        IPdfViewerRegionCaptureExpose,
        IPdfViewerCropExpose,
        IPdfViewerSaveExpose,
        IPdfViewerBrowserPrintExpose,
        IPdfViewerAnnotationCommandExpose,
        IPdfViewerAnnotationCommentExpose,
        IPdfViewerShapeExpose,
        IPdfViewerImagePlacementExpose {
    ensurePageMetricsInRange?: (startPage: number, endPage: number) => Promise<boolean>;
    admitReload?: IPdfReloadWaiterViewer['admitReload'];
    pageMetrics?: readonly IPdfPageMetric[];
    pageMetricsVersion?: number;
}
