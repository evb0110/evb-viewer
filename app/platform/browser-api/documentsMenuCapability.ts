import { clamp } from 'es-toolkit/math';
import type {
    ICreateCombinedPdfFromFilesOptions,
    IDocumentsMenuCapability,
    IOpenPdfDirectBatchProgress,
    IPdfOptimizeProgress,
    TOpenBatchProgressOperation,
} from '@contracts/electronApiDocuments';
import { parseRequestId } from '@contracts/shared';
import type { DOCUMENT_MENU_PLATFORM_FEATURE } from '@contracts/documentsPlatformFeature';
import type { TFeatureBrowserBindings } from '@contracts/platformFeature';
import { setBrowserMenuDocumentState, subscribeBrowserMenuEvent } from '@app/platform/browserMenuBar';

const openDocumentDirectBatchProgressListeners = new Set<(progress: IOpenPdfDirectBatchProgress) => void>();

export interface IBrowserBatchOpenProgressOptions extends ICreateCombinedPdfFromFilesOptions {
    requestId?: string;
    operation?: TOpenBatchProgressOperation;
}

export function emitBatchOpenProgress(
    options: IBrowserBatchOpenProgressOptions | undefined,
    processed: number,
    total: number,
    startedAt: number,
    percentCap = 100,
) {
    const requestId = options?.requestId ? parseRequestId(options.requestId) : null;
    const safeTotal = Math.max(total, 0);
    const safeProcessed = safeTotal > 0 ? clamp(processed, 0, safeTotal) : 0;
    const elapsedMs = Math.max(0, Date.now() - startedAt);
    const percent = safeTotal > 0 ? (safeProcessed / safeTotal) * percentCap : percentCap;
    const estimatedRemainingMs =
        safeProcessed > 0 && safeProcessed < safeTotal
            ? Math.max(0, Math.round((elapsedMs / safeProcessed) * (safeTotal - safeProcessed)))
            : null;
    const progress = {
        processed: safeProcessed,
        total: safeTotal,
        percent,
        elapsedMs,
        estimatedRemainingMs,
    };

    options?.onProgress?.(progress);

    if (!requestId) {
        return;
    }

    const event: IOpenPdfDirectBatchProgress = {
        operation: options?.operation ?? 'document-open',
        requestId,
        ...progress,
    };
    openDocumentDirectBatchProgressListeners.forEach((listener) => listener(event));
}

export const onBrowserOpenDocumentDirectBatchProgress = (callback: (progress: IOpenPdfDirectBatchProgress) => void) => {
    openDocumentDirectBatchProgressListeners.add(callback);
    return () => {
        openDocumentDirectBatchProgressListeners.delete(callback);
    };
};

const pdfOptimizeProgressListeners = new Set<(progress: IPdfOptimizeProgress) => void>();

export function emitBrowserPdfOptimizeProgress(progress: IPdfOptimizeProgress) {
    pdfOptimizeProgressListeners.forEach((listener) => {
        listener(progress);
    });
}

// The page's application menu (ToolbarAppMenu) dispatches desktop's menu events.
export const browserDocumentsMenuCapability = {
    setMenuDocumentState: (state) => {
        setBrowserMenuDocumentState(state);
        return Promise.resolve(undefined);
    },
    setMenuTabCount: async (_tabCount) => {},
    onPdfOptimizeProgress: (callback) => {
        pdfOptimizeProgressListeners.add(callback);
        return () => {
            pdfOptimizeProgressListeners.delete(callback);
        };
    },
    onMenuOpenPdf: subscribeBrowserMenuEvent('onMenuOpenPdf'),
    onMenuInsertImageFromFile: subscribeBrowserMenuEvent('onMenuInsertImageFromFile'),
    onMenuPasteImageFromClipboard: subscribeBrowserMenuEvent('onMenuPasteImageFromClipboard'),
    onMenuSave: subscribeBrowserMenuEvent('onMenuSave'),
    onMenuRepairSave: subscribeBrowserMenuEvent('onMenuRepairSave'),
    onMenuOptimizePdfForInteraction: subscribeBrowserMenuEvent('onMenuOptimizePdfForInteraction'),
    onMenuSaveAs: subscribeBrowserMenuEvent('onMenuSaveAs'),
    onMenuPrint: subscribeBrowserMenuEvent('onMenuPrint'),
    onMenuPrintCurrentPage: subscribeBrowserMenuEvent('onMenuPrintCurrentPage'),
    onMenuExportDocx: subscribeBrowserMenuEvent('onMenuExportDocx'),
    onMenuExportImages: subscribeBrowserMenuEvent('onMenuExportImages'),
    onMenuExportMultiPageTiff: subscribeBrowserMenuEvent('onMenuExportMultiPageTiff'),
    onMenuZoomIn: subscribeBrowserMenuEvent('onMenuZoomIn'),
    onMenuZoomOut: subscribeBrowserMenuEvent('onMenuZoomOut'),
    onMenuActualSize: subscribeBrowserMenuEvent('onMenuActualSize'),
    onMenuFitWidth: subscribeBrowserMenuEvent('onMenuFitWidth'),
    onMenuFitHeight: subscribeBrowserMenuEvent('onMenuFitHeight'),
    onMenuCrop: subscribeBrowserMenuEvent('onMenuCrop'),
    onMenuNumberPages: subscribeBrowserMenuEvent('onMenuNumberPages'),
    onMenuOpenOcr: subscribeBrowserMenuEvent('onMenuOpenOcr'),
    onMenuOpenScanCleanup: subscribeBrowserMenuEvent('onMenuOpenScanCleanup'),
    onMenuOpenAnnotations: subscribeBrowserMenuEvent('onMenuOpenAnnotations'),
    onMenuCaptureRegion: subscribeBrowserMenuEvent('onMenuCaptureRegion'),
    onMenuToggleTextReview: subscribeBrowserMenuEvent('onMenuToggleTextReview'),
    onMenuToggleContinuousScroll: subscribeBrowserMenuEvent('onMenuToggleContinuousScroll'),
    onMenuViewModeSingle: subscribeBrowserMenuEvent('onMenuViewModeSingle'),
    onMenuViewModeFacing: subscribeBrowserMenuEvent('onMenuViewModeFacing'),
    onMenuViewModeFacingFirstSingle: subscribeBrowserMenuEvent('onMenuViewModeFacingFirstSingle'),
    onMenuViewRotationCw: subscribeBrowserMenuEvent('onMenuViewRotationCw'),
    onMenuViewRotationCcw: subscribeBrowserMenuEvent('onMenuViewRotationCcw'),
    onMenuNavigateBack: subscribeBrowserMenuEvent('onMenuNavigateBack'),
    onMenuNavigateForward: subscribeBrowserMenuEvent('onMenuNavigateForward'),
    onMenuToggleAssistant: subscribeBrowserMenuEvent('onMenuToggleAssistant'),
    onMenuToggleMaximizePane: subscribeBrowserMenuEvent('onMenuToggleMaximizePane'),
    onMenuTogglePenTabletMode: subscribeBrowserMenuEvent('onMenuTogglePenTabletMode'),
    onMenuNewWhiteboard: subscribeBrowserMenuEvent('onMenuNewWhiteboard'),
    onMenuFind: subscribeBrowserMenuEvent('onMenuFind'),
    onMenuUndo: subscribeBrowserMenuEvent('onMenuUndo'),
    onMenuRedo: subscribeBrowserMenuEvent('onMenuRedo'),
    onMenuDeletePages: subscribeBrowserMenuEvent('onMenuDeletePages'),
    onMenuExtractPages: subscribeBrowserMenuEvent('onMenuExtractPages'),
    onMenuRotateCw: subscribeBrowserMenuEvent('onMenuRotateCw'),
    onMenuRotateCcw: subscribeBrowserMenuEvent('onMenuRotateCcw'),
    onMenuInsertPages: subscribeBrowserMenuEvent('onMenuInsertPages'),
    onMenuOpenRecentFile: subscribeBrowserMenuEvent('onMenuOpenRecentFile'),
    onMenuOpenExternalPaths: subscribeBrowserMenuEvent('onMenuOpenExternalPaths'),
    onMenuClearRecentFiles: subscribeBrowserMenuEvent('onMenuClearRecentFiles'),
} satisfies IDocumentsMenuCapability & TFeatureBrowserBindings<typeof DOCUMENT_MENU_PLATFORM_FEATURE>;
