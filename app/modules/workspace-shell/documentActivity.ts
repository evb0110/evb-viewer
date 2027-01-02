import { assertNever } from '@contracts/assertNever';
import type { TTranslateFn } from '@i18n-app';
import { useStageElapsedClock } from '@app/composables/useStageElapsedClock';
import { describeScanCleanupTrigger, scanCleanupRun } from '@app/modules/scan-cleanup/public/runtime';
import type { IPageOperationPresentation, usePageOpsHandlers } from '@app/modules/workspace-shell/composables/usePageOpsHandlers';
import type { IPdfOptimizeDialogNotice } from '@app/modules/workspace-shell/composables/useDocumentWorkspaceOptimizeDialog';
import type { IOptimizedPdfCandidateSession } from '@app/modules/workspace-shell/composables/file-operations/useWorkspaceSaveService';
import type { IPdfOptimizeProgress } from '@contracts/electronApiDocuments';
import type { InjectionKey, Ref } from 'vue';
import type { IWorkspaceRunningExport } from '@app/modules/workspace-shell/composables/useWorkspaceExport';
import type { TOcrPopupPresenter } from '@app/modules/ocr-panel/public/runtime';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import type { TDocumentOperationKind } from '@app/types/documentOperationKind';
import { displayProcessedCount, formatEtaDuration } from '@app/utils/progressFormatting';

export type TDocumentActivityKind =
    | 'ocr'
    | 'djvu-convert'
    | 'page-op'
    | 'raster-export'
    | 'docx-export'
    | 'share-pdf'
    | 'print-prep'
    | 'optimize'
    | 'scan-cleanup'
    | 'save';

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
    /** Keeps Cancel rendered and disabled in place while canceling or finishing. */
    cancelDisabled?: boolean;
    /** Reveals the owner's dialog or workspace in the view whose chip asked. */
    open?: (view: IDocumentActivityView) => void;
    /** Dismisses a settled outcome row. */
    dismiss?: () => void;
    /** 'overlay': the owner draws its own pane overlay, so only the tab mark shows it. */
    surface: 'chip' | 'overlay';
    /** Skip the 400 ms anti-flicker delay (used for user-confirmed modal handoffs and settled outcomes). */
    immediate?: boolean;
    /**
     * Set once the job has ended and the row only holds its outcome for the
     * owner's dialog: the row shows this tone instead of a spinner, and the tab
     * shows no busy mark for it.
     */
    settled?: 'success' | 'warning';
}

/** Whether the document has a job still running, as the tab's busy mark shows it. */
export function hasRunningDocumentActivity(activity: readonly IDocumentActivity[]) {
    return activity.some((item) => !item.settled);
}

/** Whether a tab should show as busy, including view-level mount holds (e.g. pending opens or transfers). */
export function isTabSessionBusy(
    session: Partial<Pick<IWorkspaceDocumentController, 'getView'>>,
    tabId: string,
    activity: readonly IDocumentActivity[] | null | undefined,
) {
    return hasRunningDocumentActivity(activity ?? []) || session.getView?.(tabId)?.isMountHeld.value === true;
}

const CLOSE_BLOCKING_ACTIVITY_KINDS: ReadonlySet<TDocumentActivityKind> = new Set<TDocumentActivityKind>([
    'raster-export',
    'docx-export',
    'ocr',
    'print-prep',
]);

/**
 * Whether the document has a running job (export, OCR, or print preparation) that
 * tab/window close must wait for, even when it runs without holding the lease.
 */
export function hasBlockingCloseActivity(activity: readonly IDocumentActivity[]) {
    return activity.some((item) => !item.settled && CLOSE_BLOCKING_ACTIVITY_KINDS.has(item.kind));
}

export interface IDocumentActivityHolder {
    documentActivity: Readonly<Ref<readonly IDocumentActivity[]>>;
}

export interface IBlockingDocumentActivity {
    label: string;
    cancel?: () => void;
}

const LEASE_KIND_TO_ACTIVITY_KIND: Partial<Record<TDocumentOperationKind, TDocumentActivityKind>> = {
    'page-operation': 'page-op',
    'raster-export': 'raster-export',
    'docx-export': 'docx-export',
    'share-pdf': 'share-pdf',
    'ocr-apply': 'ocr',
    'print-materialize': 'print-prep',
    'optimize-pdf': 'optimize',
};

function describeOperationLeaseKind(kind: TDocumentOperationKind, t: TTranslateFn) {
    switch (kind) {
        case 'save':
        case 'save-as':
        case 'repair-save':
            return t('status.savingChanges');
        case 'optimize-pdf':
            return t('optimizePdf.title');
        case 'page-operation':
            return t('pageOps.operationInProgress');
        case 'history':
            return t('activity.operationHistory');
        case 'docx-export':
            return t('export.statusDocx');
        case 'share-pdf':
            return t('ocr.progressStage.pdfPrep');
        case 'print-materialize':
            return t('print.preparing');
        case 'ocr-apply':
            return t('ocr.progressStage.applying');
        case 'raster-export':
            return t('export.statusImages');
        case 'recovery-snapshot':
            return t('activity.operationRecoverySnapshot');
        case 'split-capture':
            return t('activity.operationSplitCapture');
        case 'tab-transfer':
            return t('tabs.moving');
        case 'close':
            return t('activity.operationClose');
    }
}

/**
 * Describes what is currently holding close on a document: only actual close
 * blockers qualify — the activity row matching the held operation lease (or a
 * localized lease label when no row matches), or an active close-blocking
 * activity (`raster-export` / `docx-export` / `ocr` / `print-prep`) when the
 * lease is idle.
 */
export function describeBlockingActivity(
    session: Pick<IWorkspaceDocumentController, 'operationLease'> | null | undefined,
    documentActivity: readonly IDocumentActivity[] | null | undefined,
    t: TTranslateFn,
): IBlockingDocumentActivity | null {
    const activeItems = documentActivity?.filter((item) => !item.settled) ?? [];
    const activeKind = session?.operationLease.activeKind.value ?? null;
    if (activeKind) {
        const matchedKind = LEASE_KIND_TO_ACTIVITY_KIND[activeKind];
        const matchedItem = matchedKind ? activeItems.find((item) => item.kind === matchedKind) : null;
        if (matchedItem) {
            return matchedItem;
        }
        return {
            label: describeOperationLeaseKind(activeKind, t),
        };
    }
    const blockingActivity = activeItems.find((item) => CLOSE_BLOCKING_ACTIVITY_KINDS.has(item.kind));
    if (blockingActivity) {
        return blockingActivity;
    }
    return null;
}

interface IBlockingCloseToastAction {
    label: string;
    color: 'neutral';
    variant: 'outline';
    onClick: () => void;
}

export interface IBlockingCloseToastOptions {
    color: 'info';
    title: string;
    description: string;
    duration: number;
    progress: false;
    actions?: IBlockingCloseToastAction[];
}

export function createBlockingCloseToastOptions(blocking: IBlockingDocumentActivity | null, t: TTranslateFn): IBlockingCloseToastOptions {
    const title = blocking?.label ?? t('notifications.documentBusyTitle');
    const cancel = blocking?.cancel;
    return {
        color: 'info',
        title,
        description: t('notifications.closingWhenFinished'),
        duration: Number.POSITIVE_INFINITY,
        progress: false,
        ...(cancel
            ? {
                  actions: [
                      {
                          label: t('notifications.cancelBlockingActivity', { activity: title }),
                          color: 'neutral',
                          variant: 'outline',
                          onClick: () => {
                              cancel();
                          },
                      },
                  ],
              }
            : {}),
    };
}

interface IBlockingCloseToastUpdater {
    update?: (id: string | number, options: IBlockingCloseToastOptions & { actions: IBlockingCloseToastAction[] }) => void;
}

/** Keeps an open close-wait toast aligned as the blocking job transitions phases or switches documents. */
export function syncBlockingCloseToast(
    toast: IBlockingCloseToastUpdater,
    toastId: string | number,
    readBlocking: () => IBlockingDocumentActivity | null,
    t: TTranslateFn,
) {
    if (typeof toast.update !== 'function') {
        return () => undefined;
    }
    return watch(
        () => {
            const blocking = readBlocking();
            return {
                label: blocking?.label ?? null,
                cancel: blocking?.cancel,
            };
        },
        (next, previous) => {
            if (!next.label || (next.label === previous.label && next.cancel === previous.cancel)) {
                return;
            }
            const options = createBlockingCloseToastOptions({ label: next.label, ...(next.cancel ? { cancel: next.cancel } : {}) }, t);
            toast.update?.(toastId, {
                ...options,
                actions: options.actions ?? [],
            });
        },
    );
}

/** The view a chip belongs to; owners whose dialog or surface is per view reveal it there. */
export interface IDocumentActivityView {
    openDropdown: (dropdown: 'ocr') => void;
    openScanCleanup?: () => void;
}

/** Activates the pane that owns a chip's view (e.g. keyboard Details inside an inactive split pane). */
export const documentViewActivatePaneKey: InjectionKey<() => void> = Symbol('documentViewActivatePane');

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
                return t('toolbar.crop');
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
            return elapsed.value ? t('scanCleanup.activity.elapsed', { time: elapsed.value }) : '';
        }
        const count = t('activity.count', {
            completed: displayProcessedCount(current.processed, current.total),
            total: current.total,
        });
        const eta = formatEtaDuration(current.estimatedRemainingMs);
        return eta ? `${count} · ${t('activity.timeLeft', { time: eta })}` : count;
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
            ...(canCancel.value ? (cancelState.value === 'idle' ? { cancel } : { cancelDisabled: true }) : {}),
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
            cancelDisabled: true,
            surface: 'chip',
        };
    }
    const pageCount = t('export.pageCount', { count: runningExport.pageCount });
    const percent = runningExport.progressPercent;
    const progress = typeof percent === 'number' ? `${pageCount} · ${t('activity.percent', { percent: Math.round(percent) })}` : pageCount;
    if (runningExport.phase === 'committing') {
        return {
            id: 'raster-export',
            kind: 'raster-export',
            label,
            detail: progress,
            percent: percent ?? null,
            cancelDisabled: true,
            surface: 'chip',
        };
    }
    return {
        id: 'raster-export',
        kind: 'raster-export',
        label,
        detail: runningExport.canceling ? t('pageOps.canceling') : progress,
        percent: percent ?? null,
        ...(runningExport.canceling ? { cancelDisabled: true } : { cancel }),
        surface: 'chip',
    };
}

/** Preparation can be cancelled until the native verifier takes over the staged file. */
export function describeSharePdfActivity(
    isSharingPdf: boolean,
    cancel: (() => void) | undefined,
    t: TTranslateFn,
): IDocumentActivity | null {
    if (!isSharingPdf) {
        return null;
    }
    return {
        id: 'share-pdf',
        kind: 'share-pdf',
        label: t('ocr.progressStage.pdfPrep'),
        ...(cancel ? { cancel } : { cancelDisabled: true }),
        surface: 'chip',
    };
}

/** Print preparation, until the system print dialog takes over; Cancel aborts the preparation. */
export function describePrintPreparationActivity(
    isPreparing: boolean,
    cancel: () => void,
    t: TTranslateFn,
    surface: IDocumentActivity['surface'] = 'chip',
): IDocumentActivity | null {
    if (!isPreparing) {
        return null;
    }
    return {
        id: 'print-prep',
        kind: 'print-prep',
        label: t('print.preparing'),
        percent: null,
        cancel,
        surface,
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
        open: (view: IDocumentActivityView) => view.openScanCleanup?.(),
        surface: 'chip',
    };
}

interface IDjvuConversionActivityState {
    isConverting: boolean;
    phase: 'converting' | 'assembling' | 'bookmarks' | 'optimizing' | 'opening' | null;
    percent: number;
}

/** The conversion draws its own pane overlay; the projection lets the tab show it. */
export function describeDjvuConversionActivity(
    state: IDjvuConversionActivityState,
    cancel: () => void,
    t: TTranslateFn,
): IDocumentActivity | null {
    if (!state.isConverting || state.phase === 'opening') {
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
            default:
                return assertNever(state.phase);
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
    const shared = {
        id: 'ocr',
        kind: 'ocr',
        label: t('ocr.button'),
        open: (view: IDocumentActivityView) => view.openDropdown('ocr'),
        surface: 'chip',
        immediate: true,
    } as const;
    if (!ocr.isActive.value) {
        const outcome = ocr.unseenOutcome?.value ?? null;
        if (!outcome) {
            return null;
        }
        return {
            ...shared,
            detail: outcome.title,
            dismiss: ocr.dismissUnseenOutcome,
            settled: 'warning',
        };
    }
    const progress = ocr.progress.value;
    if (!progress.isRunning) {
        return { ...shared, detail: ocr.applyingStatusText.value, percent: null, cancelDisabled: true };
    }
    return {
        ...shared,
        detail:
            progress.phase === 'processing'
                ? t('activity.count', { completed: progress.processedCount, total: progress.totalPages })
                : ocr.progressStatusText.value,
        percent: ocr.progressPercent.value,
        ...(progress.status === 'cancel-requested' ? { cancelDisabled: true } : { cancel: () => void ocr.cancel() }),
    };
}

/** Shown while Save waits for the deferred content verification of the original file. */
export function describeSaveWaitActivity(isWaitingForOriginalCheck: boolean, t: TTranslateFn): IDocumentActivity | null {
    if (!isWaitingForOriginalCheck) {
        return null;
    }
    return {
        id: 'save-original-check',
        kind: 'save',
        label: t('status.savingChanges'),
        detail: t('status.checkingOriginalFile'),
        percent: null,
        surface: 'chip',
        immediate: true,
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

/** What the Optimize dialog's owner says about its session. */
interface IOptimizeActivitySource {
    isOptimizeDialogRunning: Readonly<Ref<boolean>>;
    isOptimizeDialogCancelling: Readonly<Ref<boolean>>;
    optimizeProgress: Readonly<Ref<IPdfOptimizeProgress | null>>;
    optimizeCandidate: Readonly<Ref<IOptimizedPdfCandidateSession | null>>;
    optimizeNotice: Readonly<Ref<IPdfOptimizeDialogNotice | null>>;
    openOptimizeDialog: () => boolean;
    handleCancelOptimize: () => void;
}

/**
 * Optimize keeps running when its dialog is hidden. The run shows its percent
 * with Cancel and Details; once it ends behind the hidden dialog, its ready copy
 * or its notice (such as "The document changed") waits here until Details
 * shows it.
 */
export function describeOptimizeActivity(optimize: IOptimizeActivitySource, t: TTranslateFn): IDocumentActivity | null {
    const open = () => void optimize.openOptimizeDialog();
    const label = t('optimizePdf.title');
    if (optimize.isOptimizeDialogRunning.value) {
        const percent = optimize.optimizeProgress.value?.percent ?? null;
        const cancelling = optimize.isOptimizeDialogCancelling.value;
        return {
            id: 'optimize',
            kind: 'optimize',
            label,
            detail: cancelling
                ? t('optimizePdf.cancelling')
                : t('activity.percent', { percent: Math.round(Math.max(0, Math.min(100, percent ?? 0))) }),
            percent,
            ...(cancelling ? { cancelDisabled: true } : { cancel: optimize.handleCancelOptimize }),
            open,
            surface: 'chip',
            immediate: true,
        };
    }
    if (optimize.optimizeCandidate.value) {
        return {
            id: 'optimize',
            kind: 'optimize',
            label,
            detail: t('optimizePdf.ready.title'),
            open,
            surface: 'chip',
            immediate: true,
            settled: 'success',
        };
    }
    const notice = optimize.optimizeNotice.value;
    if (notice) {
        return {
            id: 'optimize',
            kind: 'optimize',
            label,
            detail: notice.title,
            open,
            surface: 'chip',
            immediate: true,
            settled: 'warning',
        };
    }
    return null;
}
