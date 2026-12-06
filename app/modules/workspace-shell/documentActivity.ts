import type {TTranslateFn} from '@i18n-app';
import {useStageElapsedClock} from '@app/composables/useStageElapsedClock';
import {describeScanCleanupTrigger, scanCleanupRun} from '@app/modules/scan-cleanup/public/runtime';
import type {IPageOperationPresentation, usePageOpsHandlers} from '@app/modules/workspace-shell/composables/usePageOpsHandlers';
import type {IWorkspaceRunningExport} from '@app/modules/workspace-shell/composables/useWorkspaceExport';
import type {TOcrPopupPresenter} from '@app/modules/ocr-panel/public/runtime';
import {displayProcessedCount, formatEtaDuration} from '@app/utils/progressFormatting';

export type TDocumentActivityKind =
    'ocr' | 'djvu-convert' | 'page-op' | 'raster-export' | 'docx-export' | 'print-prep' | 'optimize' | 'scan-cleanup';

/**
 * One job running on a document, as its owner describes it. The list is a
 * read-only projection of the owners' own state: no job writes into it, and it
 * carries no clock, since each owner formats its own elapsed time or estimate
 * into `detail`.
 */
export interface IDocumentActivity {
    /** Stable for one run. Each owner runs one job of its kind per document at a time. */
    id: string;
    kind: TDocumentActivityKind;
    /** Localized by the owner. */
    label: string;
    /** Owner-formatted progress, such as "12/500 · 0:42 left". */
    detail?: string;
    percent?: number | null;
    /** Absent while this phase cannot be canceled. */
    cancel?: () => void;
    /** Reveals the owner's dialog in the view whose chip asked. */
    open?: (view: IDocumentActivityView) => void;
    /** 'overlay': the owner draws its own pane overlay, so only the tab mark shows it. */
    surface: 'chip' | 'overlay';
}

/** The view a chip belongs to; owners whose dialog is per view reveal it there. */
export interface IDocumentActivityView {
    openDropdown: (dropdown: 'ocr') => void;
}

type TPageOps = ReturnType<typeof usePageOpsHandlers>;

function describePageOperationTitle(operation: IPageOperationPresentation, t: TTranslateFn) {
    const operationLabel = (() => {
        switch (operation.kind) {
            case 'delete':
                return t('pageOps.deletePages');
            case 'extract':
                return t('pageOps.extractPages');
            case 'insert':
            case 'insertFile':
                return t('pageOps.insertAfter');
            case 'reorder':
            case 'move':
                return t('pageOps.movePages');
            case 'rotate':
                return operation.direction === 'ccw' ? t('pageOps.rotateCcw') : t('pageOps.rotateCw');
            case 'crop':
                return t('crop.dialogTitle');
            case 'removeCrop':
                return t('crop.removeCrop');
        }
    })();
    const countLabel =
        operation.kind === 'insertFile' ? t('combinePdf.fileCount', operation.pageCount) : t('export.pageCount', operation.pageCount);
    return `${operationLabel} · ${countLabel}`;
}

/**
 * The page operation's row. Its cancel is told once the operation ends with
 * the document unchanged, and a batch without a count shows its elapsed time
 * so long work keeps visibly moving (behavior contract I4).
 */
export function usePageOperationActivity(pageOps: TPageOps, t: TTranslateFn) {
    const toast = useToast();
    const {
        isPageOperationInProgress: inProgress,
        pageOpBatchProgress: progress,
        pageOperationPresentation: operation,
        canCancelPageOperation: canCancel,
        pageOperationCancelState: cancelState,
        lastPageOperationOutcome: lastOutcome,
        cancelActivePageOperation,
    } = pageOps;
    const elapsed = useStageElapsedClock(
        () => (inProgress.value ? (progress.value ? 'counted' : 'uncounted') : null),
        new Set(['uncounted'] as const),
    );
    let cancelRequested = false;
    function cancel() {
        cancelRequested = true;
        void cancelActivePageOperation();
    }
    watch(inProgress, (running) => {
        if (!running && cancelRequested && lastOutcome.value?.status === 'canceled') {
            toast.add({
                color: 'neutral',
                title: t('pageOps.canceled'),
            });
        }
        cancelRequested = false;
    });

    function describeDetail() {
        if (cancelState.value === 'canceling') {
            return t('pageOps.canceling');
        }
        if (cancelState.value === 'finishing') {
            return t('pageOps.finishing');
        }
        const current = progress.value;
        if (!current) {
            return elapsed.value ? t('pageOps.elapsed', {time: elapsed.value}) : '';
        }
        const count = t('activity.count', {
            completed: displayProcessedCount(current.processed, current.total),
            total: current.total,
        });
        const eta = formatEtaDuration(current.estimatedRemainingMs);
        return eta ? `${count} · ${t('activity.timeLeft', {time: eta})}` : count;
    }

    return computed<IDocumentActivity | null>(() => {
        if (!inProgress.value) {
            return null;
        }
        return {
            id: 'page-op',
            kind: 'page-op',
            label: operation.value ? describePageOperationTitle(operation.value, t) : t('pageOps.operationInProgress'),
            detail: describeDetail(),
            percent: progress.value?.percent ?? null,
            ...(canCancel.value && cancelState.value === 'idle' ? {cancel} : {}),
            surface: 'chip',
        };
    });
}

/**
 * The raster export's row. While the save-first Save runs it cannot be canceled, since that Save commits to the
 * person's file; once the export renders from its pinned revision, Cancel stops it.
 */
export function describeRasterExportActivity(
    runningExport: IWorkspaceRunningExport | null,
    cancel: () => void,
    t: TTranslateFn,
): IDocumentActivity | null {
    if (!runningExport) {
        return null;
    }
    const label = runningExport.kind === 'images' ? t('export.statusImages') : t('export.statusTiff');
    if (runningExport.phase === 'saving') {
        return {
            id: 'raster-export',
            kind: 'raster-export',
            label,
            detail: t('export.savingBeforeExport'),
            percent: null,
            surface: 'chip',
        };
    }
    const pageCount = t('export.pageCount', {count: runningExport.pageCount});
    const percent = runningExport.progressPercent;
    const progress = typeof percent === 'number' ? `${pageCount} · ${t('activity.percent', {percent: Math.round(percent)})}` : pageCount;
    return {
        id: 'raster-export',
        kind: 'raster-export',
        label,
        detail: runningExport.canceling ? t('export.canceling') : progress,
        percent: percent ?? null,
        ...(runningExport.canceling ? {} : {cancel}),
        surface: 'chip',
    };
}

/** Print preparation, until the system print dialog takes over; Cancel aborts the preparation. */
export function describePrintPreparationActivity(isPreparing: boolean, cancel: () => void, t: TTranslateFn): IDocumentActivity | null {
    if (!isPreparing) {
        return null;
    }
    return {
        id: 'print-prep',
        kind: 'print-prep',
        label: t('print.preparing'),
        percent: null,
        cancel,
        surface: 'chip',
    };
}

/** A cleanup started from this document keeps running after Done; its run is the window's, owned by this document. */
export function describeScanCleanupActivity(documentRef: string | null, totalPages: number, t: TTranslateFn): IDocumentActivity | null {
    const trigger = describeScanCleanupTrigger(documentRef, totalPages, t);
    if (!trigger.running) {
        return null;
    }
    return {
        id: 'scan-cleanup',
        kind: 'scan-cleanup',
        label: t('scanCleanup.button'),
        detail: trigger.label,
        percent: scanCleanupRun.jobState?.progress.percent ?? null,
        surface: 'chip',
    };
}

interface IDjvuConversionActivityState {
    isConverting: boolean;
    phase: 'converting' | 'assembling' | 'bookmarks' | 'optimizing' | null;
    percent: number;
}

/** The conversion draws its own pane overlay; the projection lets the tab show it. */
export function describeDjvuConversionActivity(
    state: IDjvuConversionActivityState,
    cancel: () => void,
    t: TTranslateFn,
): IDocumentActivity | null {
    if (!state.isConverting) {
        return null;
    }
    const label = (() => {
        switch (state.phase) {
            case 'converting':
                return t('djvu.overlayConverting');
            case 'assembling':
                return t('djvu.overlayAssembling');
            case 'bookmarks':
                return t('djvu.overlayBookmarks');
            case 'optimizing':
                return t('djvu.overlayOptimizing');
            case null:
                return t('djvu.overlayPreparing');
        }
    })();
    return {
        id: 'djvu-convert',
        kind: 'djvu-convert',
        label,
        percent: state.percent,
        cancel,
        surface: 'overlay',
    };
}

/**
 * The document's OCR run while it recognizes or applies. Hiding its dialog
 * keeps the run; Details reopens the dialog at the live progress. Applying
 * commits under its own lease and cannot be canceled.
 */
export function describeOcrActivity(ocr: TOcrPopupPresenter, t: TTranslateFn): IDocumentActivity | null {
    if (!ocr.isActive.value) {
        return null;
    }
    const progress = ocr.progress.value;
    const shared = {
        id: 'ocr',
        kind: 'ocr',
        label: t('ocr.button'),
        open: (view: IDocumentActivityView) => view.openDropdown('ocr'),
        surface: 'chip',
    } as const;
    if (!progress.isRunning) {
        return {...shared, detail: ocr.applyingStatusText.value, percent: null};
    }
    return {
        ...shared,
        detail:
            progress.phase === 'processing'
                ? t('activity.count', {completed: progress.processedCount, total: progress.totalPages})
                : ocr.progressStatusText.value,
        percent: ocr.progressPercent.value,
        ...(progress.status === 'cancel-requested' ? {} : {cancel: () => void ocr.cancel()}),
    };
}

/** A DOCX export, from the toolbar or the OCR results alike: the one exporter's run. */
export function describeDocxExportActivity(isExporting: boolean, cancel: () => void, t: TTranslateFn): IDocumentActivity | null {
    if (!isExporting) {
        return null;
    }
    return {
        id: 'docx-export',
        kind: 'docx-export',
        label: t('export.statusDocx'),
        cancel,
        surface: 'chip',
    };
}
