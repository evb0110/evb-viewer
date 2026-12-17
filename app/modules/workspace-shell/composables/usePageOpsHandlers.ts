import type { Ref } from 'vue';
import type { ICropMargins } from '@app/types/crop';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IDocumentRevisionInfo, TDocumentCommitReceipt } from '@contracts/documentRevision';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
import {
    createAllPageSelection,
    createExplicitPageSelection,
    invertPageSelection,
    iteratePageSelectionRanges,
    materializePageSelection,
    pageMoveRangesSelectedPageCount,
    pageSelectionCount,
} from '@pdf-core/pdfPageSelection';
import { getPageIdentityDeltaNextPageCount, type IPageIdentityDelta } from '@contracts/electronApiPageOps';
import type { IPageMoveRangeSegment, TPageMoveOperation, TPageSelection } from '@pdf-core/pdfPageSelection';
import type { IPdfSourceJob } from '@app/modules/pdf-viewer/public/documentSession';
import { usePageOperations } from '@app/modules/pdf-viewer/public/viewerState';
import type { TDocumentOperationKind } from '@app/types/documentOperationKind';
import { runDetached } from '@app/utils/asyncGuard';
import { getDocumentWorkingCopyCapability } from '@app/utils/platformDocuments';
import type { TDocumentViews } from '@app/modules/workspace-shell/document-sessions/createDocumentViews';
import { prepareDocumentViewsForRevisionSwap } from '@app/modules/workspace-shell/document-sessions/prepareDocumentViewsForRevisionSwap';

type TPageSelectionInput = number[] | TPageSelection;
type TPageRotationDelta = 90 | 180 | 270;
const PAGE_OPERATION_RANGE_LIMIT = 100_000;

export type TPageOperationPresentationKind =
    'delete' | 'extract' | 'insert' | 'insertFile' | 'reorder' | 'move' | 'rotate' | 'crop' | 'removeCrop';

export interface IPageOperationPresentation {
    kind: TPageOperationPresentationKind;
    pageCount: number;
    direction?: 'cw' | 'ccw';
    rotationDelta?: TPageRotationDelta;
}

/** The view a page operation starts from: its selection, its page context menu and its tab. */
export interface IPageOpsView {
    selectedThumbnailPages: Readonly<Ref<number[]>>;
    selectedPageSelection: Readonly<Ref<TPageSelection | null>>;
    isSelectionRevisionPending?: Readonly<Ref<boolean>>;
    setSelectedPageSelection: (selection: TPageSelection) => void;
    clearCommittedSelection: (pageCount: number) => void;
    pageContextMenu: Readonly<
        Ref<{
            visible: boolean;
            clickedPage?: number | null;
            pages: number[];
            selection?: TPageSelection | null;
        }>
    >;
    closePageContextMenu: () => void;
    emitOpenInNewTab: (path: TDocumentRef) => void;
}

export interface IPageOpsHandlersDeps {
    workingCopyPath: Ref<TDocumentRef | null>;
    documentRevisionInfo?: Ref<IDocumentRevisionInfo | null>;
    pageLabels: Ref<string[] | null>;
    pageLabelRanges?: Ref<IPdfPageLabelRange[]>;
    pageLabelsResolved?: Ref<boolean>;
    whenPageLabelsSettled?: () => Promise<void>;
    bookmarkItems: Ref<IPdfBookmarkEntry[]>;
    bookmarksResolved?: Ref<boolean>;
    /** The document's views: each keeps its own pages through an operation. */
    views: Pick<TDocumentViews, 'viewPorts'>;
    totalPages: Readonly<Ref<number>>;
    /** Commits the text editors open in every view. */
    commitPdfEditors: () => Promise<void>;
    /** Shows a rotation in every view before the rotated bytes load. */
    beginPageRotationPreview: (pages: readonly number[], rotationDelta: TPageRotationDelta) => Promise<unknown>;
    /** Redraws these pages' thumbnails in every view. */
    invalidateThumbnailPages: (pages: number[], expectedDocumentRevision?: string, options?: { rotationOnly?: boolean }) => void;
    onExportPages: (pages: TPageSelectionInput) => void;
    canMutatePages?: Ref<boolean>;
    ensureHistoryBaselineForMutation: () => Promise<boolean>;
    saveAnnotationsForPageMutation: () => Promise<boolean>;
    /** Returns the job that loads the written revision in every view, or null when nothing was published. */
    reloadWorkingCopyIntoHistory: (opts?: {
        pageIdentityDelta?: IPageIdentityDelta;
        beforePageIdentityMap?: () => (() => void) | undefined;
    }) => Promise<IPdfSourceJob | null>;
    clearOcrCache: (path: TDocumentRef) => void;
    resetSearchCache: () => void;
    ensureWorkingCopyFreshForRead?: () => Promise<boolean>;
    runWithDocumentOperationLease?: <T>(kind: TDocumentOperationKind, operation: () => Promise<T>) => Promise<T>;
}

export const usePageOpsHandlers = (deps: IPageOpsHandlersDeps) => {
    const {
        workingCopyPath,
        documentRevisionInfo,
        pageLabels,
        pageLabelRanges,
        pageLabelsResolved,
        whenPageLabelsSettled,
        bookmarkItems,
        bookmarksResolved,
        views,
        totalPages,
        onExportPages,
        canMutatePages,
        ensureHistoryBaselineForMutation,
        saveAnnotationsForPageMutation,
        reloadWorkingCopyIntoHistory,
        clearOcrCache,
        resetSearchCache,
        ensureWorkingCopyFreshForRead,
        runWithDocumentOperationLease,
    } = deps;
    // Every view previews the rotation; each withdraws its own.
    const cancelPageRotationPreview = (invalidatedPages: readonly number[]) =>
        Promise.all(
            [...views.viewPorts.value.values()].map((port) =>
                port.view.pdfViewerRef.value?.cancelPageRotationPreview?.({ invalidatedPages }),
            ),
        );
    let pendingKeepFirstDeselect: {
        view: IPageOpsView;
        expectedBefore: TPageSelection;
    } | null = null;

    function runPageOperationDetached(label: string, task: () => Promise<unknown>) {
        return runDetached(task, {
            category: 'user-visible-operation',
            scope: 'page-operations',
            message: `Failed to ${label}`,
        });
    }

    const {
        isOperationInProgress: isPageOperationInProgress,
        batchProgress: pageOpBatchProgress,
        lastOutcome: lastPageOperationOutcome,
        cancelState: pageOperationCancelState,
        canCancelOperation: canCancelPageOperation,
        cancelActiveOperation: cancelActivePageOperation,
        deletePages: pageOpsDelete,
        deletePageRanges: pageOpsDeleteRanges,
        extractPages: pageOpsExtract,
        rotatePages: pageOpsRotate,
        insertPages: pageOpsInsert,
        insertFile: pageOpsInsertFile,
        reorderPages: pageOpsReorder,
        movePages: pageOpsMove,
        cropPages: pageOpsCrop,
        removeCrop: pageOpsRemoveCrop,
    } = usePageOperations({
        workingCopyPath,
        ...(documentRevisionInfo !== undefined ? { documentRevisionInfo } : {}),
        pageLabels,
        ...(pageLabelRanges !== undefined ? { pageLabelRanges } : {}),
        ...(pageLabelsResolved !== undefined ? { pageLabelsResolved } : {}),
        ...(whenPageLabelsSettled !== undefined ? { whenPageLabelsSettled } : {}),
        bookmarkItems,
        ...(bookmarksResolved !== undefined ? { bookmarksResolved } : {}),
        ensureHistoryBaselineForMutation,
        saveAnnotationsForPageMutation,
        // The operation stays busy until every view presents the new numbering.
        reloadWorkingCopyIntoHistory: async (options) => {
            const keepFirst = pendingKeepFirstDeselect;
            pendingKeepFirstDeselect = null;
            const nextCount = options?.pageIdentityDelta ? getPageIdentityDeltaNextPageCount(options.pageIdentityDelta) : undefined;
            const job = await reloadWorkingCopyIntoHistory({
                ...options,
                ...(keepFirst && nextCount !== undefined
                    ? {
                          beforePageIdentityMap: () => {
                              if (keepFirst.view.selectedPageSelection.value !== keepFirst.expectedBefore) {
                                  return undefined;
                              }
                              return () => {
                                  keepFirst.view.clearCommittedSelection(nextCount);
                              };
                          },
                      }
                    : {}),
            });
            const outcome = await job?.finished;
            if (outcome?.status === 'failed') {
                for (const port of views.viewPorts.value.values()) {
                    port.view.resetSelectedPages();
                }
                throw outcome.error;
            }
            return job !== null;
        },
        clearOcrCache,
        resetSearchCache,
        ...(ensureWorkingCopyFreshForRead !== undefined ? { ensureWorkingCopyFreshForRead } : {}),
        ...(runWithDocumentOperationLease !== undefined ? { runWithDocumentOperationLease } : {}),
        preparePageMutationRevisionSwap: async ({ result, invalidatedPages }) => {
            const rotationDelta =
                pageOperationPresentation.value?.kind === 'rotate' ? pageOperationPresentation.value.rotationDelta : undefined;
            deps.invalidateThumbnailPages(invalidatedPages, result.documentRevision.token, { rotationOnly: rotationDelta !== undefined });
            const delta = result.pageIdentityDelta;
            try {
                const didPrepare = await prepareDocumentViewsForRevisionSwap(views, {
                    documentRevision: result.documentRevision.token,
                    invalidatedPages,
                    ...(rotationDelta === undefined ? {} : { rotationDelta }),
                    ...(delta ? { pageIdentityDelta: delta } : {}),
                });
                if (!didPrepare && rotationDelta !== undefined) {
                    await cancelPageRotationPreview(invalidatedPages);
                }
            } catch (error) {
                if (rotationDelta !== undefined) {
                    await cancelPageRotationPreview(invalidatedPages);
                }
                throw error;
            }
        },
    });

    const pageOperationPresentation = shallowRef<IPageOperationPresentation | null>(null);

    async function runTrackedPageOperation<TResult>(
        kind: TPageOperationPresentationKind,
        pageCount: number,
        run: () => Promise<TResult>,
        direction?: 'cw' | 'ccw',
        rotationDelta?: TPageRotationDelta,
    ) {
        pageOperationPresentation.value = {
            kind,
            pageCount: Math.max(1, pageCount),
            ...(direction === undefined ? {} : { direction }),
            ...(rotationDelta === undefined ? {} : { rotationDelta }),
        };
        try {
            return await run();
        } finally {
            pageOperationPresentation.value = null;
        }
    }

    function normalizePageSelectionInput(pages: TPageSelectionInput, expectedTotalPages = totalPages.value): TPageSelection {
        if (Array.isArray(pages)) {
            return createExplicitPageSelection(expectedTotalPages, pages);
        }
        return pages.pageCount === expectedTotalPages ? pages : createExplicitPageSelection(expectedTotalPages, []);
    }

    function collectCompactPageSelectionRanges(selection: TPageSelection): IPageMoveRangeSegment[] | null {
        const ranges: IPageMoveRangeSegment[] = [];
        for (const range of iteratePageSelectionRanges(selection)) {
            ranges.push(range);
            if (ranges.length > PAGE_OPERATION_RANGE_LIMIT) {
                return null;
            }
        }
        return ranges;
    }

    function getDeleteRangesForSelection(selection: TPageSelection, expectedTotalPages: number): IPageMoveRangeSegment[] | null {
        const selectedCount = pageSelectionCount(selection);
        if (selectedCount === 0) {
            return [];
        }
        if (selectedCount >= expectedTotalPages) {
            // Keep the first page so qpdf never has to create an empty PDF.
            return expectedTotalPages > 1
                ? [
                      {
                          startPage: 2,
                          endPage: expectedTotalPages,
                      },
                  ]
                : [];
        }
        return collectCompactPageSelectionRanges(selection);
    }

    function isPdfPageOperationBlocked() {
        return canMutatePages?.value === false;
    }

    async function handlePageRotate(pages: TPageSelectionInput, angle: 90 | 180 | 270, onCommitted?: TDocumentCommitReceipt) {
        if (isPdfPageOperationBlocked()) {
            return false;
        }
        const selection = normalizePageSelectionInput(pages);
        if (pageSelectionCount(selection) === 0) {
            return false;
        }
        return runTrackedPageOperation(
            'rotate',
            pageSelectionCount(selection),
            async () => {
                const invalidatedPages = Array.isArray(selection) ? [...selection] : materializePageSelection(selection);
                await deps.commitPdfEditors();
                try {
                    await deps.beginPageRotationPreview(invalidatedPages, angle);
                } catch {
                    // The page operation remains authoritative if the viewer
                    // cannot stage its immediate visual preview.
                }
                try {
                    const didRotate = await pageOpsRotate(selection, totalPages.value, angle, onCommitted);
                    if (!didRotate) {
                        await cancelPageRotationPreview(invalidatedPages);
                        return false;
                    }
                    return true;
                } catch (error) {
                    await cancelPageRotationPreview(invalidatedPages);
                    throw error;
                }
            },
            angle === 270 ? 'ccw' : 'cw',
            angle,
        );
    }

    async function handleCropPages(pages: number[] | TPageSelection, margins: ICropMargins, onCommitted?: TDocumentCommitReceipt) {
        if (isPdfPageOperationBlocked()) {
            return false;
        }
        const pageCount = Array.isArray(pages) ? pages.length : pageSelectionCount(pages);
        if (pageCount === 0) {
            return false;
        }
        return runTrackedPageOperation('crop', pageCount, () => pageOpsCrop(pages, totalPages.value, margins, onCommitted));
    }

    async function handleRemoveCrop(pages: number[] | TPageSelection, onCommitted?: TDocumentCommitReceipt) {
        if (isPdfPageOperationBlocked()) {
            return false;
        }
        const pageCount = Array.isArray(pages) ? pages.length : pageSelectionCount(pages);
        if (pageCount === 0) {
            return false;
        }
        return runTrackedPageOperation('removeCrop', pageCount, () => pageOpsRemoveCrop(pages, totalPages.value, onCommitted));
    }

    /**
     * The document's page operations as `view` starts them: they read its page
     * context menu and open what they extract next to its tab. Committed
     * structural edits remap every linked view's live selection through the
     * document's page identity transition.
     */
    function forView(view: IPageOpsView) {
        function getCurrentPageSelection(): TPageSelection {
            const selection = view.selectedPageSelection.value;
            if (selection && selection.pageCount === totalPages.value) {
                return selection;
            }
            return createExplicitPageSelection(totalPages.value, view.selectedThumbnailPages.value);
        }

        async function runStructuralPageMutation(run: () => Promise<boolean>, operation?: IPageOperationPresentation) {
            if (isPdfPageOperationBlocked()) {
                return false;
            }
            return operation ? runTrackedPageOperation(operation.kind, operation.pageCount, run) : run();
        }

        async function pageOpsDeleteForView(pages: TPageSelectionInput, expectedTotalPages: number, onCommitted?: TDocumentCommitReceipt) {
            if (!Array.isArray(pages)) {
                const selection = normalizePageSelectionInput(pages, expectedTotalPages);
                const selectedCount = pageSelectionCount(selection);
                if (selectedCount === 0) {
                    return false;
                }

                const compactDeleteRanges = getDeleteRangesForSelection(selection, expectedTotalPages);
                if (compactDeleteRanges !== null) {
                    if (compactDeleteRanges.length === 0) {
                        return false;
                    }
                    if (isPdfPageOperationBlocked() || isPageOperationInProgress.value) {
                        return false;
                    }
                    const selectionBeforeDelete = view.selectedPageSelection.value;
                    const shouldDeselectKeepFirst =
                        selectedCount >= expectedTotalPages &&
                        selectionBeforeDelete !== null &&
                        pageSelectionCount(selectionBeforeDelete) >= expectedTotalPages;
                    const keepFirstMarker = shouldDeselectKeepFirst
                        ? {
                              view,
                              expectedBefore: selectionBeforeDelete,
                          }
                        : null;
                    if (keepFirstMarker) {
                        pendingKeepFirstDeselect = keepFirstMarker;
                    }
                    try {
                        return await runStructuralPageMutation(
                            () => pageOpsDeleteRanges(compactDeleteRanges, expectedTotalPages, onCommitted),
                            {
                                kind: 'delete',
                                pageCount: selectedCount,
                            },
                        );
                    } finally {
                        if (keepFirstMarker && pendingKeepFirstDeselect === keepFirstMarker) {
                            pendingKeepFirstDeselect = null;
                        }
                    }
                }

                return runStructuralPageMutation(() => pageOpsDelete(selection, expectedTotalPages, onCommitted), {
                    kind: 'delete',
                    pageCount: selectedCount,
                });
            }
            return runStructuralPageMutation(() => pageOpsDelete(pages, expectedTotalPages, onCommitted), {
                kind: 'delete',
                pageCount: pages.length,
            });
        }

        async function pageOpsInsertForView(expectedTotalPages: number, afterPage: number, onCommitted?: TDocumentCommitReceipt) {
            return runStructuralPageMutation(() => pageOpsInsert(expectedTotalPages, afterPage, onCommitted), {
                kind: 'insert',
                pageCount: 1,
            });
        }

        async function pageOpsInsertFileForView(expectedTotalPages: number, afterPage: number, filePaths: TDocumentRef[]) {
            return runStructuralPageMutation(() => pageOpsInsertFile(expectedTotalPages, afterPage, filePaths), {
                kind: 'insertFile',
                pageCount: filePaths.length,
            });
        }

        async function pageOpsReorderForView(newOrder: number[]) {
            return runStructuralPageMutation(() => pageOpsReorder(newOrder), {
                kind: 'reorder',
                pageCount: newOrder.length,
            });
        }

        async function pageOpsMoveForView(move: TPageMoveOperation) {
            return runStructuralPageMutation(() => pageOpsMove(move), {
                kind: 'move',
                pageCount: 'ranges' in move ? pageMoveRangesSelectedPageCount(move) : move.endPage - move.startPage + 1,
            });
        }

        async function pageOpsExtractWithDjvuGuard(pages: TPageSelectionInput) {
            if (isPdfPageOperationBlocked()) {
                return false;
            }
            if (Array.isArray(pages)) {
                if (pages.length === 0) {
                    return false;
                }
                return runTrackedPageOperation('extract', pages.length, () => pageOpsExtract(pages, view.emitOpenInNewTab));
            }
            const selection = normalizePageSelectionInput(pages);
            if (pageSelectionCount(selection) === 0) {
                return false;
            }
            return runTrackedPageOperation('extract', pageSelectionCount(selection), () =>
                pageOpsExtract(selection, view.emitOpenInNewTab),
            );
        }

        // A context-menu command takes the pages the menu was opened on.
        function takeContextMenuPages() {
            const pages = view.pageContextMenu.value.selection ?? view.pageContextMenu.value.pages;
            view.closePageContextMenu();
            return pages;
        }

        function takeContextMenuClickedPage() {
            const clickedPage = view.pageContextMenu.value.clickedPage ?? view.pageContextMenu.value.pages[0];
            view.closePageContextMenu();
            return clickedPage;
        }

        function handlePageContextMenuExport() {
            const pages = takeContextMenuPages();
            if (isPdfPageOperationBlocked()) {
                return;
            }
            onExportPages(Array.isArray(pages) ? [...pages] : pages);
        }

        function handlePageContextMenuInsert(offset: 0 | 1) {
            const clickedPage = takeContextMenuClickedPage();
            if (clickedPage === undefined) {
                return;
            }
            void runPageOperationDetached('insert PDF pages', () => pageOpsInsertForView(totalPages.value, clickedPage - 1 + offset));
        }

        function handlePageFileDrop(payload: { afterPage: number; filePaths: TDocumentRef[] }) {
            const cleanupDroppedFiles = async () => {
                await Promise.allSettled(payload.filePaths.map((path) => getDocumentWorkingCopyCapability().cleanupFile(path)));
            };
            if (isPdfPageOperationBlocked() || view.isSelectionRevisionPending?.value === true) {
                return cleanupDroppedFiles();
            }
            return runPageOperationDetached('insert PDF files', () =>
                pageOpsInsertFileForView(totalPages.value, payload.afterPage, payload.filePaths),
            ).then(cleanupDroppedFiles);
        }

        function handlePageContextMenuSelectAll() {
            view.closePageContextMenu();
            if (totalPages.value > 0) {
                view.setSelectedPageSelection(createAllPageSelection(totalPages.value));
            }
        }

        function handlePageContextMenuInvertSelection() {
            view.closePageContextMenu();
            if (totalPages.value > 0) {
                view.setSelectedPageSelection(invertPageSelection(getCurrentPageSelection()));
            }
        }

        return {
            pageOpsDelete: pageOpsDeleteForView,
            pageOpsExtract: pageOpsExtractWithDjvuGuard,
            pageOpsInsert: pageOpsInsertForView,
            pageOpsReorder: pageOpsReorderForView,
            pageOpsMove: pageOpsMoveForView,
            handlePageRotate,
            handleCropPages,
            handleRemoveCrop,
            handlePageFileDrop,
            handlePageContextMenuDelete: () => {
                const pages = takeContextMenuPages();
                void runPageOperationDetached('delete PDF pages', () => pageOpsDeleteForView(pages, totalPages.value));
            },
            handlePageContextMenuExtract: () => {
                const pages = takeContextMenuPages();
                void runPageOperationDetached('extract PDF pages', () => pageOpsExtractWithDjvuGuard(pages));
            },
            handlePageContextMenuExport,
            handlePageContextMenuRotateCw: () => {
                const pages = takeContextMenuPages();
                void runPageOperationDetached('rotate PDF pages', () => handlePageRotate(pages, 90));
            },
            handlePageContextMenuRotateCcw: () => {
                const pages = takeContextMenuPages();
                void runPageOperationDetached('rotate PDF pages', () => handlePageRotate(pages, 270));
            },
            handlePageContextMenuInsertBefore: () => handlePageContextMenuInsert(0),
            handlePageContextMenuInsertAfter: () => handlePageContextMenuInsert(1),
            handlePageContextMenuSelectAll,
            handlePageContextMenuInvertSelection,
        };
    }

    return {
        isPageOperationInProgress,
        pageOperationPresentation,
        pageOpBatchProgress,
        lastPageOperationOutcome,
        pageOperationCancelState,
        canCancelPageOperation,
        cancelActivePageOperation,
        forView,
    };
};

export type TViewPageOps = ReturnType<ReturnType<typeof usePageOpsHandlers>['forView']>;
