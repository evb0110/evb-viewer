import type { Ref } from 'vue';
import { isAbortError } from '@contracts/isAbortError';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IWorkspaceDocumentDriverExportTarget } from '@app/modules/workspace-shell/viewers/workspaceDocumentDriver';
import { getFailureReceipt, type IExpectedOutcome } from '@contracts/diagnostics/failureReceipt';
import { uniq } from 'es-toolkit/array';
import { BrowserLogger } from '@app/utils/browserLogger';
import { useFailureToast } from '@app/composables/useFailureToast';
import type {
    IImageExportLocal,
    IImageExportProgress,
    TDocumentImageExportSourceKind,
    TImageExportProgressFormat,
} from '@contracts/imageExportPlatformFeature';
import { getDocumentWorkingCopyCapability, getImageExportCapability } from '@app/utils/platformDocuments';
import { createRevealInFolderToastAction, REVEAL_TOAST_DURATION_MS } from '@app/utils/revealSavedFileInFolder';
import { isBrowserDocumentRef } from '@app/utils/documentRef';
import { getErrorMessage } from '@app/utils/error';
import { stripIpcInvocationPrefix } from '@app/utils/stripIpcInvocationPrefix';
import type { TDocumentOperationKind } from '@app/types/documentOperationKind';
import { createRequestId, type TRequestId } from '@contracts/shared';
import type { TPageSelection } from '@pdf-core/pdfPageSelection';
import type { TPageNumber } from '@contracts/pageNumbers';
import {
    createAllPageSelection,
    createExplicitPageSelection,
    materializePageSelection,
    pageSelectionCount,
    requirePageNumber,
} from '@pdf-core/pdfPageSelection';

type TExportDialogMode = 'images' | 'multipage-tiff';
type TPageSelectionInput = number[] | TPageSelection;
const EXPORT_SELECTION_MATERIALIZATION_LIMIT = 100_000;

function resolveExportPageNumbers(selection: TPageSelection): number[] | undefined | null {
    const selectedCount = pageSelectionCount(selection);
    if (selectedCount === selection.pageCount) {
        return undefined;
    }
    if (selectedCount > EXPORT_SELECTION_MATERIALIZATION_LIMIT) {
        return null;
    }
    return materializePageSelection(selection);
}

type TExportSelectionResolution =
    | { kind: 'all' }
    | {
          kind: 'selection';
          selection: TPageSelection;
      }
    | { kind: 'refused' };

/**
 * The running export, as the document's activity shows it. While saving, the save-first Save to the person's file
 * runs and cannot be canceled once it commits; while rendering, the export reads its pinned revision and can be canceled.
 */
export interface IWorkspaceRunningExport {
    kind: 'images' | 'multipage-tiff';
    pageCount: number;
    phase: 'saving' | 'rendering' | 'committing';
    canceling?: boolean;
    progressPercent?: number;
}

/** The revision an export reads, with the pages bound to it: pinned under a short lease, released once the export settles. */
interface IExportSource {
    ref: TDocumentRef;
    pageNumbers: TPageNumber[] | undefined;
    release: () => Promise<void>;
}

interface IWorkspaceExportDeps {
    workingCopyPath: Ref<TDocumentRef | null>;
    exportTargets: {
        imageTarget: Ref<IWorkspaceDocumentDriverExportTarget | null>;
        multiPageTiffTarget: Ref<IWorkspaceDocumentDriverExportTarget | null>;
    };
    documentRevisionToken?: Ref<TDocumentRevisionToken | null>;
    totalPages: Ref<number>;
    /** The document has edits a save-first export saves before it reads. */
    hasUnsavedChanges?: Readonly<Ref<boolean>>;
    ensureWorkingCopyFreshForRead?: () => Promise<boolean>;
    runWithDocumentOperationLease?: <T>(kind: TDocumentOperationKind, operation: () => Promise<T>) => Promise<T>;
}

export const useWorkspaceExport = (deps: IWorkspaceExportDeps) => {
    const { t } = useTypedI18n();
    const toast = useToast();
    const { presentFailureToast } = useFailureToast();
    const {
        workingCopyPath,
        exportTargets,
        documentRevisionToken,
        totalPages,
        hasUnsavedChanges,
        ensureWorkingCopyFreshForRead,
        runWithDocumentOperationLease = async (_kind, operation) => operation(),
    } = deps;

    const isExportInProgress = ref(false);
    const runningExport = shallowRef<IWorkspaceRunningExport | null>(null);
    const exportScopeDialogOpen = ref(false);
    const exportScopeDialogMode = ref<TExportDialogMode>('images');
    const exportScopeDialogSelectedPages = shallowRef<number[]>([]);
    const exportScopeDialogPageSelection = shallowRef<TPageSelection | null>(null);
    let exportScopeDialogResolver: ((selection: TPageSelection | undefined | null) => void) | null = null;
    let exportProgressCleanup: (() => void) | null = null;
    let activeExportAbortController: AbortController | null = null;
    let exportGeneration = 0;
    let isDisposed = false;

    function abortActiveExport() {
        const controller = activeExportAbortController;
        activeExportAbortController = null;
        if (controller && !controller.signal.aborted) {
            controller.abort(new DOMException('Raster export was canceled.', 'AbortError'));
        }
    }

    /** The person's Cancel: the export stops and settles; the Save before it, once committed, stays. */
    function cancelExport() {
        const current = runningExport.value;
        if (!current || current.phase !== 'rendering' || current.canceling) {
            return;
        }
        runningExport.value = {
            ...current,
            canceling: true,
        };
        abortActiveExport();
    }

    interface IExportIdentity {
        generation: number;
        sourceKind: TDocumentImageExportSourceKind;
        sourcePath: TDocumentRef;
        workingCopyPath: TDocumentRef | null;
        requiresFreshWorkingCopy: boolean;
    }

    function captureExportIdentity(generation: number, target: IWorkspaceDocumentDriverExportTarget): IExportIdentity {
        return {
            generation,
            sourceKind: target.sourceKind,
            sourcePath: target.sourcePath,
            workingCopyPath: workingCopyPath.value,
            requiresFreshWorkingCopy: target.requiresFreshWorkingCopy,
        };
    }

    /** The document the export started from is still this one: a retired or replaced source ends the export. */
    function ownsExportSource(identity: IExportIdentity, target: IWorkspaceDocumentDriverExportTarget | null) {
        return (
            !isDisposed &&
            identity.generation === exportGeneration &&
            target?.sourceKind === identity.sourceKind &&
            target.sourcePath === identity.sourcePath &&
            target.requiresFreshWorkingCopy === identity.requiresFreshWorkingCopy &&
            workingCopyPath.value === identity.workingCopyPath
        );
    }

    function isCurrentExport(generation: number) {
        return generation === exportGeneration && !isDisposed;
    }

    function clearExportProgressSubscription() {
        exportProgressCleanup?.();
        exportProgressCleanup = null;
    }

    function createExportRequestId() {
        return createRequestId('export');
    }

    function subscribeExportProgress(
        imageExport: ReturnType<typeof getImageExportCapability>,
        requestId: TRequestId,
        format: TImageExportProgressFormat,
    ) {
        clearExportProgressSubscription();
        exportProgressCleanup = imageExport.onProgress((progress: IImageExportProgress) => {
            if (progress.requestId !== requestId || progress.format !== format) {
                return;
            }
            const current = runningExport.value;
            if (!current) {
                return;
            }
            runningExport.value = {
                ...current,
                ...(progress.phase === 'committing' ? { phase: 'committing' as const, canceling: false } : {}),
                progressPercent: progress.percent,
            };
        });
    }

    function showExportPhase(kind: IWorkspaceRunningExport['kind'], pageCount: number, phase: IWorkspaceRunningExport['phase']) {
        runningExport.value = {
            kind,
            pageCount,
            phase,
        };
    }

    function showExportSuccess(kind: IWorkspaceRunningExport['kind'], pageCount: number, revealPath?: string | null) {
        runningExport.value = null;
        const revealAction = createRevealInFolderToastAction(revealPath, {
            t,
            toast,
            presentFailureToast,
            logScope: 'workspace-export',
            logMessage: 'Exported-file reveal failed',
        });
        toast.add({
            color: 'success',
            title: kind === 'images' ? t('export.successImages') : t('export.successTiff'),
            description: t('export.pageCount', { count: pageCount }),
            ...(revealAction ? { duration: REVEAL_TOAST_DURATION_MS, actions: [revealAction] } : {}),
        });
    }

    function showExportFailure(title: string, error: unknown) {
        const failure = BrowserLogger.error(
            'workspace-export',
            'Document export failed',
            error,
            getFailureReceipt(error) ?? { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' },
        );
        presentFailureToast({
            failure,
            title,
            description: stripIpcInvocationPrefix(getErrorMessage(error)),
        });
    }

    function showExportSelectionRefusalToast() {
        BrowserLogger.warn('workspace-export', 'Export selection was rejected', {
            kind: 'expected',
            code: 'validation-rejected',
        } satisfies IExpectedOutcome);
        toast.add({
            color: 'warning',
            title: t('export.selectionTooLarge'),
        });
    }

    function showExportAlreadyRunningToast() {
        toast.add({
            color: 'warning',
            title: t('errors.export.alreadyRunning'),
        });
    }

    function normalizeExportSelectedPages(selectedPages: number[]) {
        return uniq(selectedPages)
            .filter((page) => Number.isInteger(page) && page >= 1 && page <= totalPages.value)
            .sort((left, right) => left - right);
    }

    function resolveExportSelection(selectedPages: TPageSelectionInput): TExportSelectionResolution {
        const selection = Array.isArray(selectedPages)
            ? createExplicitPageSelection(totalPages.value, normalizeExportSelectedPages(selectedPages))
            : selectedPages;
        const selectedPageCount = pageSelectionCount(selection);
        if (selectedPageCount === totalPages.value) {
            return { kind: 'all' };
        }
        if (selectedPageCount > EXPORT_SELECTION_MATERIALIZATION_LIMIT) {
            return { kind: 'refused' };
        }
        return {
            kind: 'selection',
            selection,
        };
    }

    function getSelectedPageCount(pageNumbers?: number[]) {
        return pageNumbers?.length ?? totalPages.value;
    }

    async function cleanupExportedOutputRefs(
        documentWorkingCopy: ReturnType<typeof getDocumentWorkingCopyCapability>,
        outputPaths: string[],
    ) {
        const cleanupPaths = outputPaths.flatMap((path) => {
            const documentRef = parseDocumentRef(path);
            return documentRef !== null && isBrowserDocumentRef(documentRef) ? [documentRef] : [];
        });
        if (cleanupPaths.length === 0) {
            return;
        }

        await Promise.allSettled(
            cleanupPaths.map(async (path) => {
                await documentWorkingCopy.cleanupFile(path);
            }),
        );
    }

    function resolveExportScopeDialog(selection: TPageSelection | undefined | null) {
        const resolver = exportScopeDialogResolver;
        exportScopeDialogResolver = null;
        exportScopeDialogOpen.value = false;
        if (resolver) {
            resolver(selection);
        }
    }

    function openExportScopeDialog(
        mode: TExportDialogMode,
        selectedPageSelection: TPageSelection | null,
    ): Promise<TPageSelection | undefined | null> {
        if (exportScopeDialogResolver) {
            resolveExportScopeDialog(null);
        }

        exportScopeDialogMode.value = mode;
        exportScopeDialogPageSelection.value = selectedPageSelection;
        exportScopeDialogSelectedPages.value =
            selectedPageSelection && pageSelectionCount(selectedPageSelection) <= EXPORT_SELECTION_MATERIALIZATION_LIMIT
                ? materializePageSelection(selectedPageSelection)
                : [];
        exportScopeDialogOpen.value = true;

        return new Promise((resolve) => {
            exportScopeDialogResolver = resolve;
        });
    }

    function handleExportScopeDialogSubmit(payload: { pageNumbers?: number[]; pageSelection?: TPageSelection }) {
        resolveExportScopeDialog(
            payload.pageSelection ?? (payload.pageNumbers ? createExplicitPageSelection(totalPages.value, payload.pageNumbers) : undefined),
        );
    }

    function handleExportScopeDialogOpenChange(isOpen: boolean) {
        if (isOpen) {
            return;
        }
        if (exportScopeDialogResolver) {
            resolveExportScopeDialog(null);
        } else {
            exportScopeDialogOpen.value = false;
        }
    }

    /** Binds the selection to the document as it is under the lease: every page must still exist. */
    function bindExportPages(pageNumbers: number[] | undefined) {
        return pageNumbers?.map((pageNumber) => requirePageNumber(pageNumber, totalPages.value));
    }

    /**
     * Pins the revision the export reads, under a short turn of the document's lease: desktop pins it without a copy,
     * elsewhere the document is copied. A source that is not the working copy (a DjVu) is never written, so it is read
     * as it is. The lease is released before the render, so Save, Undo and page operations do not wait for the export.
     */
    function pinExportSource(
        identity: IExportIdentity,
        targetRef: Ref<IWorkspaceDocumentDriverExportTarget | null>,
        pageNumbers: number[] | undefined,
        signal: AbortSignal,
    ) {
        return runWithDocumentOperationLease('raster-export', async (): Promise<IExportSource> => {
            signal.throwIfAborted();
            if (!ownsExportSource(identity, targetRef.value)) {
                throw new DOMException('The exported document changed before export', 'AbortError');
            }
            const boundPageNumbers = bindExportPages(pageNumbers);
            if (!identity.requiresFreshWorkingCopy) {
                return {
                    ref: identity.sourcePath,
                    pageNumbers: boundPageNumbers,
                    release: async () => undefined,
                };
            }
            const workingCopies = getDocumentWorkingCopyCapability();
            const { pinDocumentRevision, releasePinnedDocumentRevision } = workingCopies;
            const revision = documentRevisionToken?.value ?? null;
            if (pinDocumentRevision && releasePinnedDocumentRevision && revision !== null) {
                const pinnedRef = await pinDocumentRevision(identity.sourcePath, revision);
                return {
                    ref: pinnedRef,
                    pageNumbers: boundPageNumbers,
                    release: () => releasePinnedDocumentRevision(pinnedRef),
                };
            }
            const copyRef = await workingCopies.createWorkingCopyFromPath(identity.sourcePath);
            return {
                ref: copyRef,
                pageNumbers: boundPageNumbers,
                release: () => workingCopies.cleanupFile(copyRef),
            };
        });
    }

    async function releaseExportSource(source: IExportSource | null) {
        await source?.release().catch((error: unknown) => {
            BrowserLogger.warn('workspace-export', 'Failed to release the pinned export source', { error: getErrorMessage(error) });
        });
    }

    type TRasterExportResult =
        | Awaited<ReturnType<ReturnType<typeof getImageExportCapability>['exportPdfToImages']>>
        | Awaited<ReturnType<ReturnType<typeof getImageExportCapability>['exportPdfToMultiPageTiff']>>;

    async function finishRasterExport(
        kind: IWorkspaceRunningExport['kind'],
        result: TRasterExportResult,
        selectedPageCount: number,
        generation: number,
    ) {
        const outputPaths = result.outputPaths ?? ('outputPath' in result && result.outputPath ? [result.outputPath] : []);
        await cleanupExportedOutputRefs(getDocumentWorkingCopyCapability(), outputPaths);
        if (!isCurrentExport(generation)) {
            return;
        }
        if (result.success && (kind === 'images' || outputPaths.length > 0)) {
            showExportSuccess(
                kind,
                kind === 'images' ? outputPaths.length || selectedPageCount : selectedPageCount,
                outputPaths[0] ?? null,
            );
            return;
        }
        runningExport.value = null;
        if (!result.canceled) {
            const title = kind === 'images' ? t('errors.export.images') : t('errors.export.multiPageTiff');
            showExportFailure(title, 'error' in result && typeof result.error === 'string' ? result.error : title);
        }
    }

    /**
     * One raster export: a save-first Save that cannot be canceled, then a short lease that pins the revision, then a
     * cancellable render from the pin, which is released once it settles. A desktop export is canceled by its request id;
     * one that runs in the page takes the signal, and pins its source only after its destination picker, so the picker
     * still opens inside the click's activation.
     */
    async function runRasterExport(
        kind: IWorkspaceRunningExport['kind'],
        targetRef: Ref<IWorkspaceDocumentDriverExportTarget | null>,
        pageNumbers: number[] | undefined,
    ) {
        const target = targetRef.value;
        if (!target) {
            isExportInProgress.value = false;
            return;
        }
        const selectedPageCount = getSelectedPageCount(pageNumbers);
        abortActiveExport();
        const generation = ++exportGeneration;
        const abortController = new AbortController();
        activeExportAbortController = abortController;
        const { signal } = abortController;
        const identity = captureExportIdentity(generation, target);
        // A document that retires or is replaced ends its export. Its edits do not: the export reads its pin.
        const stopRetirementWatch = watch([workingCopyPath, targetRef], () => {
            if (!ownsExportSource(identity, targetRef.value) && !signal.aborted) {
                abortController.abort(new DOMException('The exported document retired.', 'AbortError'));
            }
        });
        // Set by the pin, which runs inside the export where the picker comes first; released once the export settles.
        const held: { source: IExportSource | null } = { source: null };
        let stopNativeCancellation = () => {};
        try {
            if (identity.requiresFreshWorkingCopy && ensureWorkingCopyFreshForRead) {
                if (hasUnsavedChanges?.value) {
                    showExportPhase(kind, selectedPageCount, 'saving');
                }
                const isFreshForRead = await ensureWorkingCopyFreshForRead();
                if (!isFreshForRead || signal.aborted || !ownsExportSource(identity, targetRef.value)) {
                    if (isCurrentExport(generation)) {
                        runningExport.value = null;
                    }
                    return;
                }
            }
            showExportPhase(kind, selectedPageCount, 'rendering');
            const imageExport = getImageExportCapability();
            const requestId = createExportRequestId();
            const { cancelExport: cancelNativeExport } = imageExport;
            let local: IImageExportLocal | undefined;
            let exportRef: TDocumentRef;
            let exportPageNumbers: TPageNumber[] | undefined;
            if (typeof cancelNativeExport === 'function') {
                const source = await pinExportSource(identity, targetRef, pageNumbers, signal);
                held.source = source;
                // A Cancel while the pin was taken ends the export before it starts.
                signal.throwIfAborted();
                exportRef = source.ref;
                exportPageNumbers = source.pageNumbers;
                const cancelPendingExport = () => {
                    void cancelNativeExport(requestId).catch(() => undefined);
                };
                signal.addEventListener('abort', cancelPendingExport, { once: true });
                stopNativeCancellation = () => signal.removeEventListener('abort', cancelPendingExport);
            } else {
                // The export runs in this page: it ends on the signal, and pins once its picker has a destination.
                exportRef = identity.sourcePath;
                exportPageNumbers = bindExportPages(pageNumbers);
                local = {
                    signal,
                    ...(totalPages.value > 0 ? { totalPages: totalPages.value } : {}),
                    onCommitStarted: () => {
                        const current = runningExport.value;
                        if (current && isCurrentExport(generation)) {
                            runningExport.value = {
                                ...current,
                                phase: 'committing',
                                canceling: false,
                            };
                        }
                    },
                    pinSource: async () => {
                        const source = await pinExportSource(identity, targetRef, pageNumbers, signal);
                        held.source = source;
                        return source.ref;
                    },
                };
            }
            subscribeExportProgress(imageExport, requestId, kind);
            const result =
                kind === 'images'
                    ? await imageExport.exportPdfToImages(exportRef, exportPageNumbers, requestId, identity.sourceKind, local)
                    : await imageExport.exportPdfToMultiPageTiff(exportRef, exportPageNumbers, requestId, identity.sourceKind, local);
            await finishRasterExport(kind, result, selectedPageCount, generation);
        } catch (error) {
            if (!isCurrentExport(generation)) {
                return;
            }
            runningExport.value = null;
            if (!(signal.aborted && isAbortError(error))) {
                showExportFailure(kind === 'images' ? t('errors.export.images') : t('errors.export.multiPageTiff'), error);
            }
        } finally {
            stopNativeCancellation();
            stopRetirementWatch();
            await releaseExportSource(held.source);
            if (activeExportAbortController === abortController) {
                activeExportAbortController = null;
            }
            if (generation === exportGeneration) {
                clearExportProgressSubscription();
                isExportInProgress.value = false;
            }
        }
    }

    async function handleRasterExport(
        target: Ref<unknown>,
        kind: 'images' | 'multipage-tiff',
        run: (pageNumbers: number[] | undefined) => Promise<void>,
        selectedPages: TPageSelectionInput,
    ) {
        if (isExportInProgress.value) {
            showExportAlreadyRunningToast();
            return;
        }
        if (!target.value) {
            return;
        }
        isExportInProgress.value = true;
        let exportStarted = false;
        try {
            const resolvedSelection = resolveExportSelection(selectedPages);
            if (resolvedSelection.kind === 'refused') {
                showExportSelectionRefusalToast();
                return;
            }
            const initialSelection =
                resolvedSelection.kind === 'all' ? createAllPageSelection(totalPages.value) : resolvedSelection.selection;
            const selection = await openExportScopeDialog(kind, initialSelection);
            if (selection === null) {
                return;
            }
            const pageNumbers = selection === undefined ? undefined : resolveExportPageNumbers(selection);
            if (pageNumbers === null) {
                showExportSelectionRefusalToast();
                return;
            }
            exportStarted = true;
            await run(pageNumbers);
        } finally {
            if (!exportStarted) {
                isExportInProgress.value = false;
            }
        }
    }

    function handleExportImages(selectedPages: TPageSelectionInput = []) {
        return handleRasterExport(
            exportTargets.imageTarget,
            'images',
            (pageNumbers) => runRasterExport('images', exportTargets.imageTarget, pageNumbers),
            selectedPages,
        );
    }

    function handleExportMultiPageTiff(selectedPages: TPageSelectionInput = []) {
        return handleRasterExport(
            exportTargets.multiPageTiffTarget,
            'multipage-tiff',
            (pageNumbers) => runRasterExport('multipage-tiff', exportTargets.multiPageTiffTarget, pageNumbers),
            selectedPages,
        );
    }

    onScopeDispose(() => {
        isDisposed = true;
        exportGeneration += 1;
        abortActiveExport();
        clearExportProgressSubscription();
        if (exportScopeDialogResolver) {
            resolveExportScopeDialog(null);
        }
    });

    return {
        isExportInProgress,
        runningExport,
        cancelExport,
        exportScopeDialogOpen,
        exportScopeDialogMode,
        exportScopeDialogSelectedPages,
        exportScopeDialogPageSelection,
        handleExportScopeDialogSubmit,
        handleExportScopeDialogOpenChange,
        handleExportImages,
        handleExportMultiPageTiff,
    };
};
