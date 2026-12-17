import type { TDocumentRef } from '@contracts/documentRef';
import type { ICropMargins } from '@app/types/crop';
import type { TPageMoveOperation } from '@contracts/pageNumbers';
import type { IDocumentRevisionInfo, TDocumentCommitReceipt } from '@contracts/documentRevision';
import type { TDocumentInstanceId } from '@contracts/documentInstanceId';
import type { TOpenFileResult } from '@contracts/electronApiDocuments';
import type { TSplitPayload } from '@contracts/windowTabs';
import type { IWorkspaceCheckpointTab } from '@contracts/workspaceCheckpoint';
import type { TWorkspaceCommandTarget } from '@app/modules/workspace-shell/document-sessions/workspaceCommandTarget';
import type { IWorkspaceReaderFollow } from '@app/modules/workspace-shell/document-sessions/recentReadingView';
import type { IPdfPageShapeRead } from '@app/modules/workspace-shell/composables/document-session/resolvePdfOpeningGeometry';
import type {
    IAnnotationCommentSummary,
    IAnnotationInventoryCompleteness,
    TAnnotationCommentsStatus,
    TAnnotationTool,
} from '@app/types/annotations';
import type { IAnnotationNoteWindowViewModel } from '@app/types/annotationNoteWindow';
import type { IWorkspaceDocumentRecoveryPort } from '@app/types/workspaceDocumentRecovery';
import type { TFitMode, TPdfViewRotation, TPdfViewMode, TZoomMode } from '@contracts/shared';
import type { IDocumentNavigationTicket } from '@app/modules/document-viewer/public/navigation';
import type { TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';
import type { TDocumentSidebarTab } from '@app/modules/document-viewer/public/sidebar';
import type { TOcrPopupPresenter } from '@app/modules/ocr-panel/public/runtime';
import type { IPdfSemanticAnchor, IScrollToPageOptions } from '@app/modules/pdf-viewer/public/viewerTypes';
import type { TDocumentOpenOutcome } from '@app/types/documentOpenOutcome';
import type { IDocumentOperationOwnership } from '@app/types/documentOperationKind';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { IFailureToastAction } from '@app/composables/useFailureToast';

export type TSaveDotState = 'idle' | 'saving' | 'failed' | 'dirty' | 'clean';
export type TSharePdfState = 'ready' | 'disabled' | 'sharing';

export interface IWorkspaceToolbarSnapshot {
    documentTitle: string;
    fileSizeLabel: string;
    saveDotState: TSaveDotState;
    localPdfSaveKey?: 'localPdf.saveManaged' | 'localPdf.saveCopy' | 'localPdf.saveSearchable' | undefined;
    /** Absent when the host or document doesn't support sharing a current PDF. */
    sharePdfState?: TSharePdfState | undefined;
    saveDotAriaLabel: string;
    annotationTool: TAnnotationTool;
    compactSearchOpen: boolean;
    immersiveChromeHidden: boolean;
    hasPdf: boolean;
    /** The presentation's document: a PDF, a DjVu source, or one still opening. */
    toolbarHasPdf: boolean;
    /** The presentation's busy state: the document takes no commands yet. */
    documentBusy: boolean;
    canToggleSidebar: boolean;
    ocrActionDisabled: boolean;
    /** A running OCR can always be opened to see its progress or cancel it. */
    ocrTriggerDisabled: boolean;
    scanCleanupDisabled: boolean;
    initialVisualReady: boolean;
    hasOpeningPageShell?: boolean;
    viewerCapabilities: IWorkspaceViewerCapabilities;
    hasOpenError: boolean;
    isPreparingPrint: boolean;
    canSave: boolean;
    /** A job owns the document's bytes (OCR, DjVu conversion, a long export): commits wait, reading stays live. */
    isMutationLocked: boolean;
    canRepairSave: boolean;
    canOptimizePdf: boolean;
    canUndo: boolean;
    canRedo: boolean;
    canNavigateBack?: boolean;
    canNavigateForward?: boolean;
    canExportDocx: boolean;
    isSaving: boolean;
    isSavingAs: boolean;
    isAnySaving: boolean;
    isHistoryBusy: boolean;
    isExportingDocx: boolean;
    isFitWidthActive: boolean;
    isFitHeightActive: boolean;
    showSidebar: boolean;
    sidebarVisible: boolean;
    sidebarTab?: TDocumentSidebarTab;
    sidebarWidth?: number;
    showTextReview?: boolean;
    textReviewWidth?: number;
    dragMode: boolean;
    continuousScroll: boolean;
    isDjvuMode: boolean;
    isCapturingRegion: boolean;
    isCropSelecting: boolean;
    isPlacingPageNote: boolean;
    zoom: number;
    effectiveZoom: number;
    zoomMode: TZoomMode;
    fitMode: TFitMode;
    viewMode: TPdfViewMode;
    viewRotation: TPdfViewRotation;
    currentPage: number;
    totalPages: number;
    selectedPageCount?: number;
    isPageOperationInProgress?: boolean;
}

export interface IWorkspaceViewerCapabilities {
    closeableDocument: boolean;
    conversionBanner: boolean;
    conversionDialog: boolean;
    crop: boolean;
    equalizePageWidths: boolean;
    optimizePdf: boolean;
    pdfDocument: boolean;
    pdfMutationActions: boolean;
    print: boolean;
    regionCapture: boolean;
    repairSave: boolean;
    save: boolean;
    saveAs: boolean;
    sidebar: boolean;
    continuousScroll: boolean;
    viewMode: boolean;
    viewRotation: boolean;
}

export function createDefaultWorkspaceViewerCapabilities(): IWorkspaceViewerCapabilities {
    return {
        closeableDocument: false,
        conversionBanner: false,
        conversionDialog: false,
        crop: false,
        equalizePageWidths: false,
        optimizePdf: false,
        pdfDocument: false,
        pdfMutationActions: false,
        print: false,
        regionCapture: false,
        repairSave: false,
        save: false,
        saveAs: false,
        sidebar: false,
        continuousScroll: false,
        viewMode: false,
        viewRotation: false,
    };
}

export function createDefaultWorkspaceToolbarSnapshot(): IWorkspaceToolbarSnapshot {
    return {
        documentTitle: '',
        fileSizeLabel: '',
        saveDotState: 'idle',
        saveDotAriaLabel: '',
        annotationTool: 'none',
        compactSearchOpen: false,
        immersiveChromeHidden: false,
        hasPdf: false,
        toolbarHasPdf: false,
        documentBusy: false,
        canToggleSidebar: false,
        ocrActionDisabled: true,
        ocrTriggerDisabled: true,
        scanCleanupDisabled: true,
        initialVisualReady: false,
        viewerCapabilities: createDefaultWorkspaceViewerCapabilities(),
        hasOpenError: false,
        isPreparingPrint: false,
        canSave: false,
        isMutationLocked: false,
        canRepairSave: false,
        canOptimizePdf: false,
        canUndo: false,
        canRedo: false,
        canNavigateBack: false,
        canNavigateForward: false,
        canExportDocx: false,
        isSaving: false,
        isSavingAs: false,
        isAnySaving: false,
        isHistoryBusy: false,
        isExportingDocx: false,
        isFitWidthActive: false,
        isFitHeightActive: false,
        showSidebar: false,
        sidebarVisible: false,
        sidebarTab: 'thumbnails',
        sidebarWidth: 272,
        dragMode: false,
        continuousScroll: true,
        isDjvuMode: false,
        isCapturingRegion: false,
        isCropSelecting: false,
        isPlacingPageNote: false,
        zoom: 1,
        effectiveZoom: 1,
        zoomMode: 'custom',
        fitMode: 'width',
        viewMode: 'single',
        viewRotation: 0,
        currentPage: 1,
        totalPages: 0,
        selectedPageCount: 0,
        isPageOperationInProgress: false,
    };
}

/** Why the last open failed, while the workspace still holds that failure. */
export interface IWorkspaceOpenFailure {
    message: string;
    failure: IFailureReceipt | null;
    /** What failed, when it is not the open itself, such as a crashed workspace. */
    title?: string;
    /** Kept for Copy details instead of the message. */
    technicalDetails?: string;
    actions?: IFailureToastAction[];
    /** The file the open was for, when the failure itself names it. */
    fileName?: string | null;
}
export type { TDocumentCommitReceipt } from '@contracts/documentRevision';

export interface IWorkspaceAgentCommandContext {
    signal: AbortSignal;
    documentIdentity: IDocumentRevisionInfo | null;
    documentInstanceId: TDocumentInstanceId | null;
    commandTarget?: TWorkspaceCommandTarget;
    assertCurrentDocument: (options?: { allowRevisionChange?: boolean }) => void;
    /** Receives a revision the command itself committed; only that one may succeed it. */
    recordDocumentCommit?: TDocumentCommitReceipt;
}

export interface IWorkspaceAutomationStateSnapshot {
    /** Revision identity for the bytes currently opened by the workspace. */
    documentIdentity: IDocumentRevisionInfo | null;
    pageLabels?: string[] | null;
    pageLabelRanges?: Array<{
        startPage: number;
        style: 'D' | 'R' | 'r' | 'A' | 'a' | null;
        prefix: string;
        startNumber: number;
    }>;
    pageLabelsResolved?: boolean;
    openingPage?: number | null;
    openingPageResolved?: boolean;
    isPageOperationInProgress?: boolean;
    totalPages?: number;
    annotationComments: IAnnotationCommentSummary[];
    annotationCommentsStatus: TAnnotationCommentsStatus;
    /**
     * Completeness of the background annotation inventory behind
     * `annotationComments`, or `null` when no inventory pass has reported yet.
     *
     * An automation client reads `annotationComments` as the document's
     * annotations; without this field a scan truncated by a cap or a page read
     * failure is indistinguishable from a full listing.
     */
    annotationInventory: IAnnotationInventoryCompleteness | null;
    annotationDirty: boolean;
    dirtyState?: {
        annotationDirty: boolean;
        bookmarksDirty: boolean;
        fileDirty: boolean;
        recoveryDirtyBaseline?: boolean;
        hasAnnotationChanges: boolean;
        annotationDirtyEntityCount: number;
        hasPendingUnsavedChanges: boolean;
        pageLabelsDirty: boolean;
        openingPageDirty?: boolean;
        pendingEmbeddedAnnotationDeleteCount: number;
    };
    /**
     * Source path for the document currently represented by the workspace.
     * DjVu workspaces publish their native source here so automation can
     * identify the rendered file without requiring a PDF projection.
     */
    originalPath: TDocumentRef | null;
    pdfSourceState?: {
        hasInMemoryData: boolean;
        reloadKind: 'blob' | 'none' | 'path';
        reloadPath: TDocumentRef | null;
    };
    requiresSaveAsOnFirstSave?: boolean;
    sortedAnnotationNoteWindows: IAnnotationNoteWindowViewModel[];
    workingCopyPath: TDocumentRef | null;
}

/** The command and state surface a mounted DocumentWorkspace publishes to its tab controller. */
/** The reader toolbar's presentation that its snapshot does not carry. */
export interface IReaderToolbarState {
    snapshot: IWorkspaceToolbarSnapshot;
    hasPdf: boolean;
    isOpeningDocument: boolean;
    canToggleSidebar?: boolean;
    documentBusy?: boolean;
    controlsDisabled?: boolean;
    pageDropdownTotalPages?: number;
    pageLabels?: TDocumentPageLabelLookup;
    navigationTicket?: IDocumentNavigationTicket | null;
    physicalPage?: number;
    ocr?: TOcrPopupPresenter;
    ocrWorkingCopyPath: TDocumentRef | null;
    ocrExternalError?: string | null;
    ocrIsExportingDocx?: boolean;
    ocrPopupOpen: boolean;
    zoomDropdownOpen: boolean;
    pageDropdownOpen: boolean;
}

/**
 * What a reader lends the window's one reader toolbar: its presentation and
 * the handlers for the toolbar's events. The window keeps the toolbar mounted
 * and rebinds it when another view becomes active.
 */
export interface IReaderToolbarBinding {
    /** Reactive: a computed that reads it tracks the reader's state. */
    readState(): IReaderToolbarState;
    readonly listeners: Readonly<Record<string, (...args: never[]) => void>>;
}

export interface IWorkspaceExpose extends IWorkspaceDocumentRecoveryPort {
    hasPdf: { value: boolean } | boolean;
    handleSave: () => Promise<boolean>;
    handleRepairSave: () => Promise<boolean>;
    handleOptimizePdfForInteraction: () => Promise<boolean>;
    handleSaveAs: () => Promise<boolean>;
    handleSharePdf: () => Promise<void>;
    handlePrint: () => void | Promise<void>;
    handlePrintCurrentPage: () => void | Promise<void>;
    handleUndo: () => void;
    handleRedo: () => void;
    handleSelectAll: () => void;
    handleOpenFileFromUi: () => Promise<boolean>;
    handleCombineImages: () => Promise<boolean>;
    handleOpenFileDirectWithPersist: (path: TDocumentRef, pageShape?: IPdfPageShapeRead | null) => Promise<boolean>;
    handleOpenFileDirectBatchWithPersist: (paths: TDocumentRef[]) => Promise<boolean>;
    handleOpenFileWithResult: (result: TOpenFileResult) => Promise<boolean>;
    handleCloseFileFromUi: (options?: {
        persist?: boolean;
        /** The lease turn the close runs in; without it the close takes its own. */
        ownership?: IDocumentOperationOwnership;
        onCloseCommit?: () => Promise<void> | void;
    }) => Promise<boolean>;
    handleExportDocx: () => Promise<void>;
    handleExportImages: () => Promise<void>;
    handleExportMultiPageTiff: () => Promise<void>;
    handleZoomIn: () => void;
    handleZoomOut: () => void;
    handleFitWidth: () => void;
    handleFitHeight: () => void;
    handleActualSize: () => void;
    setCustomZoomFromDisplay: (displayZoom: number) => void;
    handleGoToPage: (page: number, options?: IScrollToPageOptions) => IDocumentNavigationTicket | null | undefined;
    handleNavigateBack: () => boolean;
    handleNavigateForward: () => boolean;
    handleToggleSidebar: () => void;
    /** Opens the sidebar's search panel and focuses its field. */
    handleOpenSearch: () => void;
    handleToggleTextReview: () => void;
    handleToggleContinuousScroll: () => void;
    handleEnableDragMode: () => void;
    handleDisableDragMode: () => void;
    handleCaptureRegion: () => void;
    handleCrop: () => void;
    handleQuickNote: () => void;
    handleInsertImageFromFile: () => Promise<void>;
    handlePasteImageFromClipboard: () => Promise<void>;
    handleViewModeSingle: () => void;
    handleViewModeFacing: () => void;
    handleViewModeFacingFirstSingle: () => void;
    handleViewRotationCw: () => void;
    handleViewRotationCcw: () => void;
    restoreViewState: (
        state: Pick<IWorkspaceCheckpointTab, 'currentPage' | 'zoom' | 'zoomMode' | 'continuousScroll' | 'viewMode' | 'viewRotation'>,
    ) => void;
    handleDeletePages: () => void;
    handleExtractPages: () => void;
    handleRotateCw: (pages?: number[]) => Promise<boolean>;
    handleRotateCcw: (pages?: number[]) => Promise<boolean>;
    handleInsertPages: () => void;
    handlePageDelete: (pages: number[]) => void;
    handlePageReorder: (order: number[]) => void;
    handlePageMove: (move: TPageMoveOperation) => void;
    handlePageRotate: (pages: number[], angle: 90 | 270) => Promise<boolean>;
    handleCropPages: (pages: number[], margins: ICropMargins) => Promise<boolean>;
    handleConvertToPdf: () => void;
    handleOpenOcr: () => void;
    handleOpenScanCleanup: () => void;
    /** Captures the document at `page`, by default the page this view reads. */
    captureSplitPayload: (page?: number, ownership?: () => void) => Promise<TSplitPayload>;
    restoreSplitPayload: (
        payload: TSplitPayload,
        transactionId?: string,
        captureOpenedTarget?: () => () => boolean,
    ) => Promise<TDocumentOpenOutcome>;
    closeAllDropdowns: () => void;
    getToolbarSnapshot: () => IWorkspaceToolbarSnapshot;
    focusCompactSearch: () => void;
    openCompactAnnotationTools?: () => void;
    /** What this reader lends the window's one reader toolbar while it is the active view. */
    readerToolbar: IReaderToolbarBinding;
    getOpenFailure: () => IWorkspaceOpenFailure | null;
    waitForDocumentOpenSettled: () => Promise<void>;
    runAgentAction: (
        actionId: string,
        input?: Record<string, unknown>,
        options?: { dryRun?: boolean },
        context?: IWorkspaceAgentCommandContext,
    ) => Promise<Record<string, unknown>>;
    readAgentResource: (uri: string, context?: IWorkspaceAgentCommandContext) => Promise<Record<string, unknown>>;
    commentAtPoint?: (pageNumber: number, pageX: number, pageY: number, options?: { preferTextAnchor?: boolean }) => Promise<boolean>;
    getAllShapes?: () => unknown[];
    getAutomationStateSnapshot: () => IWorkspaceAutomationStateSnapshot;
    getDeletedEmbeddedShapeAnnotationIds?: () => string[];
    getDeletedEmbeddedShapeStableKeys?: () => string[];
    handleOcrComplete?: (payload: unknown) => Promise<void>;
    highlightSelection?: () => Promise<boolean>;
    scrollToPage?: (page: number) => void;
    /** Where the view reads: the point of a page at its center. */
    captureReadingAnchor?: () => IPdfSemanticAnchor | null;
    /** Settles once the view shows its reading point in its current box (see the view port). */
    whenLayoutPlaced?: () => Promise<void>;
    /** Follows the reader from now, so their moves outrank a restored place. */
    followReader?: () => IWorkspaceReaderFollow;
}
