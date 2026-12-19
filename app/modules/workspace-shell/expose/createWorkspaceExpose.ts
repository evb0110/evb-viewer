import { localPdfSaveKey } from '@app/utils/managedDocuments';
import type { Ref } from 'vue';
import { cloneDeep } from 'es-toolkit/object';
import type { TPageSelection } from '@pdf-core/pdfPageSelection';
import { pageSelectionCount, parsePageNumber } from '@pdf-core/pdfPageSelection';
import type {
    IWorkspaceExpose,
    IWorkspaceAutomationStateSnapshot,
    IWorkspaceToolbarSnapshot,
    IWorkspaceViewerCapabilities,
    TSaveDotState,
} from '@app/types/workspaceExpose';
import type { IDocumentNavigationTicket } from '@app/modules/document-viewer/public/navigation';
import type { IScrollToPageOptions } from '@app/modules/pdf-viewer/public/viewerTypes';
import type { TDocumentContext } from '@app/modules/workspace-shell/documentContext';
import type { TDocumentViewContext } from '@app/modules/workspace-shell/documentViewContext';
import { stepPdfViewRotation } from '@app/utils/pdfViewRotation';

/** Commands and display state the workspace owns beyond the document context. */
export interface IWorkspaceExposeOwners extends Pick<
    IWorkspaceExpose,
    | 'handleSave'
    | 'handleOptimizePdfForInteraction'
    | 'handleSaveAs'
    | 'handleExportDocx'
    | 'handleInsertImageFromFile'
    | 'handlePasteImageFromClipboard'
    | 'handleCrop'
    | 'handleNumberPages'
    | 'waitForDocumentOpenSettled'
    | 'runAgentAction'
    | 'readAgentResource'
    | 'readerToolbar'
    | 'openCompactAnnotationTools'
> {
    handleGoToPage: (page: number, options?: IScrollToPageOptions) => IDocumentNavigationTicket | null | undefined;
    ensurePdfProjectionForEdit: () => Promise<boolean>;
    statusBar: {
        statusFileName: Readonly<Ref<string>>;
        statusFileSizeLabel: Readonly<Ref<string>>;
        statusSaveDotState: Readonly<Ref<TSaveDotState>>;
        statusSaveDotAriaLabel: Readonly<Ref<string>>;
    };
    immersiveChromeHidden: Readonly<Ref<boolean>>;
    initialVisualReady: Readonly<Ref<boolean>>;
    toolbarHasPdf: Readonly<Ref<boolean>>;
    documentBusy: Readonly<Ref<boolean>>;
    canToggleSidebar: Readonly<Ref<boolean>>;
    sidebarVisible: Readonly<Ref<boolean>>;
    ocrActionDisabled: Readonly<Ref<boolean>>;
    ocrTriggerDisabled: Readonly<Ref<boolean>>;
    scanCleanupDisabled: Readonly<Ref<boolean>>;
    canRepairSave: Readonly<Ref<boolean>>;
    canOptimizePdf: Readonly<Ref<boolean>>;
    sharePdfState: Readonly<Ref<IWorkspaceToolbarSnapshot['sharePdfState']>>;
    canExportDocx: Readonly<Ref<boolean>>;
    viewerCapabilities: Readonly<Ref<IWorkspaceViewerCapabilities>>;
}

function selectedPagePayloadCount(payload: number[] | TPageSelection) {
    return Array.isArray(payload) ? payload.length : pageSelectionCount(payload);
}

function normalizeToolbarSnapshotPage(page: number | undefined, minimum = 1) {
    if (typeof page !== 'number' || !Number.isFinite(page)) {
        return minimum;
    }
    return Math.max(minimum, Math.floor(page));
}

/** Builds the workspace command surface that tabs, menus and automation call. */
export function createWorkspaceExpose(
    document: TDocumentContext,
    viewContext: TDocumentViewContext,
    owners: IWorkspaceExposeOwners,
): IWorkspaceExpose {
    const { t } = useTypedI18n();
    const {
        file,
        save,
        history,
        isOpeningDocument,
        annotations,
        metadata: { pageLabelState, bookmarkState, openingPageState },
        exportWorkflow,
    } = document;
    // The document's commands as this view starts them, with its page and selection.
    const { view, search, navigation, openSurface, viewerDefaults, pageOps, fileOps, print } = viewContext;
    const viewerCapabilities = () => owners.viewerCapabilities.value;
    const hasOpenError = () => Boolean(file.pdfError.value) || Boolean(file.djvuError.value);
    const pdfViewer = () => view.pdfViewerRef.value;

    function getSelectedPagePayload() {
        const selection = view.selectedPageSelection.value;
        return selection?.pageCount === view.totalPages.value ? selection : view.selectedThumbnailPages.value;
    }

    async function handleSaveFromCommandSurface() {
        if (
            document.isMoving.value ||
            !file.hasPdf.value ||
            save.isAnySaving.value ||
            history.isHistoryBusy.value ||
            !viewerCapabilities().save
        ) {
            return false;
        }
        return owners.handleSave();
    }

    function getToolbarSnapshot(): IWorkspaceToolbarSnapshot {
        const isOpening = isOpeningDocument.value;
        // While a document opens, page one prevents stale position from the
        // replaced document leaking into the new open.
        const currentPage = isOpening ? 1 : normalizeToolbarSnapshotPage(view.currentPage.value);
        const totalPages = normalizeToolbarSnapshotPage(view.totalPages.value, isOpening ? 0 : currentPage);
        const zoom = view.zoom.value;
        return {
            documentTitle: owners.statusBar.statusFileName.value,
            fileSizeLabel: owners.statusBar.statusFileSizeLabel.value,
            saveDotState: owners.statusBar.statusSaveDotState.value,
            localPdfSaveKey: localPdfSaveKey(file.originalPath.value, file.workingCopyPath.value),
            sharePdfState: owners.sharePdfState.value,
            saveDotAriaLabel: owners.statusBar.statusSaveDotAriaLabel.value,
            annotationTool: viewContext.annotationTool.value,
            compactSearchOpen: viewContext.isCompactSearchOpen.value,
            immersiveChromeHidden: owners.immersiveChromeHidden.value,
            hasPdf: file.hasPdf.value,
            toolbarHasPdf: owners.toolbarHasPdf.value,
            documentBusy: owners.documentBusy.value,
            canToggleSidebar: owners.canToggleSidebar.value,
            ocrActionDisabled: owners.ocrActionDisabled.value,
            ocrTriggerDisabled: owners.ocrTriggerDisabled.value,
            scanCleanupDisabled: owners.scanCleanupDisabled.value,
            initialVisualReady: owners.initialVisualReady.value,
            hasOpeningPageShell: openSurface.snapshot.value.openingPageFrame !== null,
            hasOpenError: hasOpenError(),
            isPreparingPrint: print.isPreparingPrint.value,
            canRepairSave: owners.canRepairSave.value,
            canOptimizePdf: owners.canOptimizePdf.value,
            canNavigateBack: !document.isMoving.value && viewContext.navigationHistory.canNavigateBack.value,
            canNavigateForward: !document.isMoving.value && viewContext.navigationHistory.canNavigateForward.value,
            canExportDocx: owners.canExportDocx.value,
            isExportingDocx: document.docxExport.isExporting.value,
            isFitWidthActive: navigation.isFitWidthActive.value,
            isFitHeightActive: navigation.isFitHeightActive.value,
            showSidebar: view.showSidebar.value,
            sidebarVisible: owners.sidebarVisible.value,
            sidebarTab: view.sidebarTab.value,
            sidebarWidth: search.sidebarWidth.value,
            showTextReview: view.showTextReview.value,
            ...(view.textReviewWidth.value !== undefined ? { textReviewWidth: view.textReviewWidth.value } : {}),
            dragMode: view.dragMode.value,
            continuousScroll: view.continuousScroll.value,
            isDjvuMode: file.isDjvuMode.value,
            viewerCapabilities: viewerCapabilities(),
            isCapturingRegion: pdfViewer()?.isCapturingRegion ?? false,
            isCropSelecting: viewContext.crop.isCropSelecting.value,
            zoom,
            effectiveZoom: view.effectiveZoom.value,
            zoomMode: view.zoomMode.value,
            fitMode: view.fitMode.value,
            viewMode: view.viewMode.value,
            viewRotation: view.viewRotation.value,
            currentPage,
            totalPages,
            selectedPageCount: selectedPagePayloadCount(getSelectedPagePayload()),
            isPageOperationInProgress: pageOps.isPageOperationInProgress.value,
            ...document.editState.value,
        };
    }

    // A view command the reader issues (toolbar, menu, keyboard) moves the
    // view as a scroll does; a saved view restored as state does not.
    function readerCommand(command: () => void) {
        return () => {
            view.documentViewerRef.value?.observeReaderCommand?.();
            command();
        };
    }

    function getAutomationStateSnapshot(): IWorkspaceAutomationStateSnapshot {
        const reloadSrc = file.pdfReloadSrc.value;
        return {
            documentIdentity: file.documentRevisionInfo.value,
            annotationComments: [...annotations.annotationComments.value],
            annotationCommentsStatus: annotations.annotationCommentsStatus.value,
            annotationInventory: cloneDeep(annotations.annotationInventory.value),
            annotationDirty: annotations.annotationDirty.value,
            pageLabels: pageLabelState.pageLabels.value,
            pageLabelRanges: structuredClone(pageLabelState.pageLabelRanges.value),
            pageLabelsResolved: pageLabelState.pageLabelsResolved.value,
            openingPage: openingPageState.openingPage.value,
            openingPageResolved: openingPageState.openingPageResolved.value,
            isPageOperationInProgress: pageOps.isPageOperationInProgress.value,
            totalPages: view.totalPages.value,
            dirtyState: {
                annotationDirty: annotations.annotationDirty.value,
                bookmarksDirty: bookmarkState.bookmarksDirty.value,
                fileDirty: file.isDirty.value,
                recoveryDirtyBaseline: file.recoveryDirtyBaseline.value,
                hasAnnotationChanges: annotations.hasAnnotationChanges(),
                annotationDirtyEntityCount: pdfViewer()?.getAnnotationDirtyEntityCount?.() ?? 0,
                hasPendingUnsavedChanges: save.hasPendingUnsavedChanges.value,
                pageLabelsDirty: pageLabelState.pageLabelsDirty.value,
                openingPageDirty: openingPageState.openingPageDirty.value,
                pendingEmbeddedAnnotationDeleteCount: annotations.pendingEmbeddedAnnotationDeleteCount.value,
            },
            originalPath: file.originalPath.value,
            pdfSourceState: {
                hasInMemoryData: file.pdfData.value !== null,
                reloadKind: reloadSrc instanceof Blob ? 'blob' : (reloadSrc?.kind ?? 'none'),
                reloadPath: reloadSrc instanceof Blob ? null : (reloadSrc?.path ?? null),
            },
            requiresSaveAsOnFirstSave: file.requiresSaveAsOnFirstSave.value,
            sortedAnnotationNoteWindows: annotations.sortedAnnotationNoteWindows.value.map((note) => ({
                ...note,
                markerRect: note.markerRect ? { ...note.markerRect } : null,
            })),
            workingCopyPath: file.workingCopyPath.value,
        };
    }

    async function runPageOperation(operation: () => Promise<boolean>) {
        return !document.isMoving.value && (await owners.ensurePdfProjectionForEdit()) && operation();
    }

    function whenCapable(capability: keyof IWorkspaceViewerCapabilities, action: () => void) {
        return () => {
            if (!document.isMoving.value && viewerCapabilities()[capability]) {
                action();
            }
        };
    }

    return {
        hasPdf: file.hasPdf,
        handleSaveAs: () => (document.isMoving.value ? Promise.resolve(false) : owners.handleSaveAs()),
        handleSharePdf: async () => {
            if (viewContext.isActive.value && owners.sharePdfState.value === 'ready') {
                await save.handleSharePdf();
            }
        },
        handlePrint: print.handlePrint,
        handlePrintCurrentPage: () => {
            void print.handlePrintCurrentPage();
        },
        handleUndo: () => {
            if (!document.isMoving.value) {
                void history.handleUndo();
            }
        },
        handleRedo: () => {
            if (!document.isMoving.value) {
                void history.handleRedo();
            }
        },
        handleOpenFileFromUi: fileOps.handleOpenFileFromUi,
        handleCombineImages: fileOps.handleCombineImages,
        handleOpenFileDirectWithPersist: fileOps.handleOpenFileDirectWithPersist,
        handleOpenFileDirectBatchWithPersist: fileOps.handleOpenFileDirectBatchWithPersist,
        handleOpenFileWithResult: fileOps.handleOpenFileWithResult,
        handleCloseFileFromUi: fileOps.handleCloseFileFromUi,
        handleExportDocx: owners.handleExportDocx,
        handleExportImages: () => exportWorkflow.handleExportImages(),
        handleExportMultiPageTiff: () => exportWorkflow.handleExportMultiPageTiff(),
        handleGoToPage: owners.handleGoToPage,
        handleToggleSidebar: () => {
            view.showSidebar.value = !view.showSidebar.value;
        },
        handleOpenSearch: () => {
            viewContext.openViewSearch();
        },
        handleEnableDragMode: () => {
            void viewContext.annotationToolState.handleAnnotationToolChange('none', { dragMode: true });
        },
        handleDisableDragMode: () => {
            void viewContext.annotationToolState.handleAnnotationToolChange('none');
        },
        handleQuickNote: () => {
            if (!document.isMoving.value) {
                void viewContext.annotationActions.handleQuickNoteAction();
            }
        },
        handleInsertImageFromFile: async () => {
            if (!document.isMoving.value) {
                await owners.handleInsertImageFromFile();
            }
        },
        handlePasteImageFromClipboard: async () => {
            if (!document.isMoving.value) {
                await owners.handlePasteImageFromClipboard();
            }
        },
        handlePageDelete: (pages) => {
            void runPageOperation(() => pageOps.pageOpsDelete(pages, view.totalPages.value));
        },
        handlePageReorder: (order) => {
            void runPageOperation(() => pageOps.pageOpsReorder(order));
        },
        handlePageMove: (move) => {
            void runPageOperation(() => pageOps.pageOpsMove(move));
        },
        captureSplitPayload: (page, ownership) => document.splitPayload.captureSplitPayload(page ?? view.currentPage.value, ownership),
        restoreSplitPayload: (...args) => document.splitPayload.restoreSplitPayload(viewContext, ...args),
        closeAllDropdowns: view.closeAllDropdowns,
        readerToolbar: owners.readerToolbar,
        waitForDocumentOpenSettled: owners.waitForDocumentOpenSettled,
        runAgentAction: async (...args) => {
            if (document.isMoving.value) {
                throw new Error(t('tabs.moving'));
            }
            return owners.runAgentAction(...args);
        },
        readAgentResource: owners.readAgentResource,
        handleOcrComplete: async (payload) => {
            await document.ocr.applyResult(payload as Parameters<typeof document.ocr.applyResult>[0]);
        },
        getWorkspaceDocumentRefs: () => ({
            sourceRef: document.file.originalPath.value,
            workingCopyRef: document.file.workingCopyPath.value,
            wasEncrypted: document.file.wasEncrypted.value,
            requiresSaveAsOnFirstSave: document.file.requiresSaveAsOnFirstSave.value,
        }),
        captureCanonicalAnnotationRecovery: document.recovery.capture,
        commitDocumentDrafts: document.recovery.commitDrafts,
        holdDocumentDrafts: document.recovery.holdDrafts,
        restoreCanonicalAnnotationRecovery: (value) => document.recovery.restoreCanonicalAnnotationRecovery(pdfViewer(), value),
        handlePageRotate: (pages, angle) => runPageOperation(() => pageOps.handlePageRotate(pages, angle)),
        handleCropPages: (pages, margins) => runPageOperation(() => pageOps.handleCropPages(pages, margins)),
        handleSave: handleSaveFromCommandSurface,
        handleSelectAll: () => {
            pdfViewer()?.selectAllAnnotations?.();
        },
        handleRepairSave: async () => owners.canRepairSave.value && save.handleRepairSave(),
        handleOptimizePdfForInteraction: async () => owners.canOptimizePdf.value && owners.handleOptimizePdfForInteraction(),
        handleZoomIn: viewerDefaults.handleZoomIn,
        handleZoomOut: viewerDefaults.handleZoomOut,
        handleFitWidth: () => {
            navigation.handleFitMode('width');
        },
        handleFitHeight: () => {
            navigation.handleFitMode('height');
        },
        handleActualSize: viewerDefaults.handleActualSize,
        handleNavigateBack: () => !document.isMoving.value && viewContext.navigationHistory.goBack(),
        handleNavigateForward: () => !document.isMoving.value && viewContext.navigationHistory.goForward(),
        setCustomZoomFromDisplay: viewerDefaults.setCustomZoomFromDisplay,
        handleCaptureRegion: whenCapable('regionCapture', viewContext.handleCaptureRegion),
        handleCrop: whenCapable('crop', owners.handleCrop),
        handleNumberPages: whenCapable('pdfMutationActions', owners.handleNumberPages),
        handleOpenAnnotations: whenCapable('pdfMutationActions', search.openAnnotations),
        handleToggleTextReview: whenCapable(
            'pdfDocument',
            readerCommand(() => {
                if (!file.isDjvuMode.value) {
                    view.showTextReview.value = !view.showTextReview.value;
                    if (search.isSidebarOverlay.value) {
                        view.showSidebar.value = false;
                    }
                }
            }),
        ),
        handleToggleContinuousScroll: whenCapable(
            'continuousScroll',
            readerCommand(() => {
                view.continuousScroll.value = !view.continuousScroll.value;
            }),
        ),
        handleViewModeSingle: whenCapable(
            'viewMode',
            readerCommand(() => {
                view.viewMode.value = 'single';
            }),
        ),
        handleViewModeFacing: whenCapable(
            'viewMode',
            readerCommand(() => {
                view.viewMode.value = 'facing';
            }),
        ),
        handleViewModeFacingFirstSingle: whenCapable(
            'viewMode',
            readerCommand(() => {
                view.viewMode.value = 'facing-first-single';
            }),
        ),
        handleViewRotationCw: whenCapable(
            'viewRotation',
            readerCommand(() => {
                view.viewRotation.value = stepPdfViewRotation(view.viewRotation.value, 'clockwise');
            }),
        ),
        handleViewRotationCcw: whenCapable(
            'viewRotation',
            readerCommand(() => {
                view.viewRotation.value = stepPdfViewRotation(view.viewRotation.value, 'counterclockwise');
            }),
        ),
        restoreViewState: (state) => {
            const capabilities = viewerCapabilities();
            viewerDefaults.applyView({
                ...state,
                continuousScroll: capabilities.continuousScroll ? state.continuousScroll : null,
                viewMode: capabilities.viewMode ? state.viewMode : null,
                viewRotation: capabilities.viewRotation ? state.viewRotation : null,
            });
            if (state.currentPage !== null) {
                owners.handleGoToPage(state.currentPage);
            }
        },
        handleDeletePages: () => {
            const pages = getSelectedPagePayload();
            if (selectedPagePayloadCount(pages) > 0) {
                void runPageOperation(() => pageOps.pageOpsDelete(pages, view.totalPages.value));
            }
        },
        handleExtractPages: () => {
            const pages = getSelectedPagePayload();
            if (selectedPagePayloadCount(pages) > 0) {
                void runPageOperation(() => pageOps.pageOpsExtract(pages));
            }
        },
        handleRotateCw: (explicitPages?: number[]) => {
            const pages = explicitPages ?? getSelectedPagePayload();
            if (selectedPagePayloadCount(pages) === 0) {
                return Promise.resolve(false);
            }
            return runPageOperation(() => pageOps.handlePageRotate(pages, 90));
        },
        handleRotateCcw: (explicitPages?: number[]) => {
            const pages = explicitPages ?? getSelectedPagePayload();
            if (selectedPagePayloadCount(pages) === 0) {
                return Promise.resolve(false);
            }
            return runPageOperation(() => pageOps.handlePageRotate(pages, 270));
        },
        handleInsertPages: () => {
            void runPageOperation(() => pageOps.pageOpsInsert(view.totalPages.value, view.totalPages.value));
        },
        handleConvertToPdf: () => {
            if (viewerCapabilities().conversionDialog) {
                file.openConvertDialog();
                return;
            }
            void fileOps.handleOpenFileFromUi();
        },
        handleOpenOcr: () => {
            viewContext.djvuProjection.handleDropdownOpen('ocr', true);
        },
        handleOpenScanCleanup: () => {
            viewContext.scanCleanup.openScanCleanup();
        },
        getToolbarSnapshot,
        ...(owners.openCompactAnnotationTools ? { openCompactAnnotationTools: owners.openCompactAnnotationTools } : {}),
        getOpenFailure: () => {
            const message = file.pdfError.value ?? file.djvuError.value;
            const presentation = file.pdfFailurePresentation.value;
            return message
                ? {
                      message: presentation?.description ?? String(message),
                      failure: presentation?.failure ?? null,
                      ...(presentation?.technicalDetails ? { technicalDetails: presentation.technicalDetails } : {}),
                      ...(presentation?.actions ? { actions: presentation.actions } : {}),
                  }
                : null;
        },
        getAutomationStateSnapshot,
        scrollToPage: (page: number) => {
            view.documentViewerRef.value?.scrollToPage(page);
        },
        captureReadingAnchor: () => view.documentViewerRef.value?.captureReadingAnchor?.() ?? null,
        whenLayoutPlaced: viewContext.whenLayoutPlaced,
        followReader: () => {
            // The reader outranks a restored place: their navigation, or a move of
            // the view (scroll, wheel, press, view command) since this began, leaves
            // it where they took it; the opening's own navigations are restores.
            // Moves are counted by the viewer chassis's interaction authority, which
            // outlives the PDF/DjVu routing that hides and re-shows it; only a
            // different chassis counts its moves from its own start.
            const startTicket = openSurface.navigationTicket.value;
            let readEpoch = view.documentViewerRef.value?.getReaderInteractionEpoch ?? null;
            let baseline = readEpoch?.() ?? null;
            let moved = false;
            const readerMoved = () => {
                const ticket = openSurface.navigationTicket.value;
                const epoch = readEpoch?.() ?? null;
                moved ||=
                    (ticket !== startTicket && (ticket?.request.source ?? 'restore') !== 'restore') ||
                    (epoch !== null && baseline !== null && epoch > baseline);
                const authority = view.documentViewerRef.value?.getReaderInteractionEpoch;
                if (authority && authority !== readEpoch) {
                    readEpoch = authority;
                    baseline = 0;
                }
                return moved;
            };
            const stop = watchSyncEffect(readerMoved);
            let withdrawSeed = () => {};
            return {
                moved: readerMoved,
                seed: (state, source) => {
                    withdrawSeed = viewerDefaults.seedViewForSource(state, source);
                },
                finish: () => {
                    stop();
                    withdrawSeed();
                },
            };
        },
        getAllShapes: () => pdfViewer()?.getAllShapes?.() ?? [],
        getDeletedEmbeddedShapeAnnotationIds: () => pdfViewer()?.getDeletedEmbeddedShapeAnnotationIds?.() ?? [],
        getDeletedEmbeddedShapeStableKeys: () => pdfViewer()?.getDeletedEmbeddedShapeStableKeys?.() ?? [],
        highlightSelection: () =>
            !document.isMoving.value ? (pdfViewer()?.highlightSelection?.() ?? Promise.resolve(false)) : Promise.resolve(false),
        commentAtPoint: (pageNumber, pageX, pageY, options) => {
            const parsedPageNumber = parsePageNumber(pageNumber);
            return document.isMoving.value || parsedPageNumber === null
                ? Promise.resolve(false)
                : (pdfViewer()?.commentAtPoint?.(parsedPageNumber, pageX, pageY, options) ?? Promise.resolve(false));
        },
    };
}
