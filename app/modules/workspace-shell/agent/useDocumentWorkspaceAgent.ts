import type { TAnnotationTool } from '@app/types/annotations';
import { formatPageIndicatorWithOptions } from '@app/modules/document-viewer/public/pageLabels';
import { normalizePdfOpeningPage } from '@app/modules/pdf-viewer/public/viewerState';
import { isNoteEligibleComment } from '@app/modules/pdf-viewer/public/annotations';
import { isRecord } from '@contracts/runtimeGuards';
import { createAgentCommandAbortError } from '@app/modules/workspace-shell/agent/documentWorkspaceAgentInputs';
import type {
    IAgentOcrRunOptions,
    IUseDocumentWorkspaceAgentOptions,
    TWorkspaceAgentSidebarTab,
} from '@app/modules/workspace-shell/agent/documentWorkspaceAgentTypes';
import type { TDocumentContext } from '@app/modules/workspace-shell/documentContext';
import type { TDocumentViewContext } from '@app/modules/workspace-shell/documentViewContext';
import { createDefaultWorkspaceViewerCapabilities, type IWorkspaceAgentCommandContext } from '@app/types/workspaceExpose';
import { createDocumentAgentAnnotations } from '@app/modules/workspace-shell/agent/createDocumentAgentAnnotations';
import { createDocumentAgentAnnotationNoteActions } from '@app/modules/workspace-shell/agent/createDocumentAgentAnnotationNoteActions';
import { createDocumentAgentBookmarks } from '@app/modules/workspace-shell/agent/createDocumentAgentBookmarks';
import { createDocumentAgentFilePageHistoryActions } from '@app/modules/workspace-shell/agent/createDocumentAgentFilePageHistoryActions';
import { createDocumentAgentPageImageCapture } from '@app/modules/workspace-shell/agent/createDocumentAgentPageImageCapture';
import { createDocumentAgentPageLabels } from '@app/modules/workspace-shell/agent/createDocumentAgentPageLabels';
import { createDocumentAgentResources } from '@app/modules/workspace-shell/agent/createDocumentAgentResources';
import {
    createAgentActionHandlerRegistry,
    type IAgentActionExecutionPolicy,
} from '@app/modules/workspace-shell/agent/documentWorkspaceAgentActionRegistry';
import { createDocumentWorkspaceAgentParsers } from '@app/modules/workspace-shell/agent/createDocumentWorkspaceAgentParsers';
import { pageSelectionCount, requirePageNumber } from '@pdf-core/pdfPageSelection';
export type { IOcrPopupAgentExpose } from '@app/modules/workspace-shell/agent/documentWorkspaceAgentTypes';

export const createDocumentWorkspaceAgent = (options: IUseDocumentWorkspaceAgentOptions) => {
    const {
        annotationComments,
        annotationCommentsStatus,
        annotationInventory,
        annotationDirty,
        annotationTool,
        bookmarkItems,
        bookmarksDirty,
        getBookmarksRevision,
        canSave,
        canUndo,
        canRedo,
        closeAllDropdowns,
        continuousScroll,
        currentPage,
        documentIdentity,
        fitMode,
        handleActualSize,
        handleAnnotationFocusComment,
        handleAnnotationToolChange,
        handleBookmarksChange,
        updateTextMarkupColorWithHistory,
        handleDeleteAnnotationComment,
        handleDropdownOpen,
        handleExportDocx,
        handleExportImages,
        handleExportMultiPageTiff,
        handleFitMode,
        handleGoToPage,
        handleOpenAnnotationNote,
        handleOpenFileFromUi,
        handleRepairSave,
        handleOptimizePdfForInteraction,
        handleUndo,
        handleRedo,
        handlePageLabelRangesUpdate,
        handleOpeningPageUpdate,
        handlePageRotate,
        handlePrint,
        handlePrintCurrentPage,
        handleQuickNoteAction,
        handleSave,
        handleSaveAs,
        handleZoomIn,
        handleZoomOut,
        hasPdf,
        isAnySaving,
        isDjvuMode,
        isExportingDocx,
        isMutationLocked,
        ocrPopupOpen,
        ocr,
        openConvertDialog,
        originalPath,
        pageLabelRanges,
        pageLabels,
        pageLabelsDirty,
        whenPageLabelsSettled,
        openingPage,
        openingPageDirty,
        openingPageResolved,
        whenOpeningPageSettled,
        pageOpsDelete,
        pageOpsExtract,
        pageOpsInsert,
        handleCropPages,
        handleRemoveCrop,
        pdfViewerRef,
        persistAnnotationNote,
        selectedPageSelection,
        selectedThumbnailPages,
        showConvertDialog,
        showSidebar,
        sidebarTab,
        sortedAnnotationNoteWindows,
        t,
        tabId,
        totalPages,
        updateAnnotationNoteText,
        viewMode,
        viewerCapabilities,
        waitForDocumentOpenSettled,
        workingCopyPath,
        zoom,
    } = options;

    function getSelectedPagePayload() {
        const selection = selectedPageSelection?.value;
        return selection?.pageCount === totalPages.value ? selection : selectedThumbnailPages.value;
    }

    function describeSelectedPagePayload(payload: ReturnType<typeof getSelectedPagePayload>) {
        return Array.isArray(payload)
            ? { selectedPages: payload }
            : {
                  selectedPageCount: pageSelectionCount(payload),
                  selectedPageSelection: payload,
              };
    }

    const pageLabelsAgent = createDocumentAgentPageLabels({
        handlePageLabelRangesUpdate,
        pageLabelModel: options.pageLabelModel,
        pageLabelsResolved: options.pageLabelsResolved,
        pageLabelRanges,
        pageLabels,
        pageLabelsDirty,
        totalPages,
    });
    const bookmarksAgent = createDocumentAgentBookmarks({
        bookmarkItems,
        bookmarksDirty,
        getBookmarksRevision,
        handleBookmarksChange,
        t,
        totalPages,
    });
    const pageImageAgent = createDocumentAgentPageImageCapture({
        currentPage,
        handleGoToPage,
        pdfViewerRef,
        totalPages,
    });
    const annotationsAgent = createDocumentAgentAnnotations({
        annotationComments,
        currentPage,
    });

    const {
        applyAgentPageLabelPlan,
        applyAgentPageLabelsToRange,
        createAgentPageLabelSnapshot,
        getAgentPageLabelRangesInput,
        previewAgentPageLabelPlan,
        setAgentPageLabels,
        updateAgentPageLabelRanges,
    } = pageLabelsAgent;
    const {
        addAgentBookmark,
        addAgentBookmarks,
        applyAgentBookmarkPlan,
        createAgentBookmarkSnapshot,
        deleteAgentBookmark,
        deleteAgentBookmarks,
        previewAgentBookmarkPlan,
        setAgentBookmarkStyle,
        setAgentBookmarkTree,
        updateAgentBookmark,
    } = bookmarksAgent;
    const { captureAgentPageImage } = pageImageAgent;
    const {
        findAgentAnnotationComment,
        getAgentPointNoteCreateOptions,
        getAgentShapeCreateOptions,
        getAgentTextMarkupCreateOptions,
        normalizeAgentAnnotationComment,
        patchLatestAgentPointNoteMarkerRect,
    } = annotationsAgent;
    function createAgentOpeningPageSnapshot() {
        const count = Math.max(0, totalPages.value);
        const explicitOpeningPage = openingPage?.value ?? null;
        const effectiveOpeningPage = count > 0 ? (explicitOpeningPage ?? 1) : null;
        const labelLookup = options.pageLabelModel?.value ?? pageLabels.value ?? null;
        return {
            schemaVersion: 1,
            totalPages: count,
            openingPage: explicitOpeningPage,
            effectiveOpeningPage,
            isDefault: explicitOpeningPage === null,
            openingPageLabel: effectiveOpeningPage === null ? null : formatPageIndicatorWithOptions(effectiveOpeningPage, labelLookup),
            dirty: openingPageDirty?.value === true,
            resolved: openingPageResolved?.value !== false,
        };
    }

    function parseAgentOpeningPageSetInput(input: Record<string, unknown>, actionId: string): number | null {
        const hasPage = Object.prototype.hasOwnProperty.call(input, 'page');
        const hasPageNumber = Object.prototype.hasOwnProperty.call(input, 'pageNumber');
        const raw = hasPage ? input.page : hasPageNumber ? input.pageNumber : undefined;
        if (raw === undefined) {
            throw new Error(`${actionId} requires page (one-based page number, or 1 / null to reset to default page 1).`);
        }
        if (raw === null) {
            return null;
        }
        if (typeof raw !== 'number' || !Number.isSafeInteger(raw) || raw < 1) {
            throw new Error(`${actionId} page must be a positive integer or null.`);
        }
        if (totalPages.value > 0 && raw > totalPages.value) {
            throw new Error(`${actionId} page ${raw} is outside 1..${totalPages.value}.`);
        }
        const normalized = normalizePdfOpeningPage(raw, totalPages.value);
        if (normalized === undefined) {
            throw new Error(`${actionId} page ${raw} is not valid for this document.`);
        }
        return normalized;
    }

    const { readAgentResource: readDocumentAgentResource } = createDocumentAgentResources({
        annotationComments,
        annotationCommentsStatus,
        annotationInventory,
        annotationDirty,
        canSave,
        createAgentBookmarkSnapshot,
        createAgentPageLabelSnapshot,
        createAgentOpeningPageSnapshot,
        currentPage,
        hasPdf,
        isAnySaving,
        normalizeAgentAnnotationComment,
        originalPath,
        sortedAnnotationNoteWindows,
        tabId,
        totalPages,
        whenPageLabelsSettled,
        whenOpeningPageSettled,
        workingCopyPath,
    });
    const {
        getAgentOcrRunOptions,
        parseAgentActionInput,
        parseAgentAnnotationRef,
        parseAgentAnnotationToolInput,
        parseAgentBookmarkBatchInput,
        parseAgentBookmarkPathBatchInput,
        parseAgentBookmarkPathInput,
        parseAgentBookmarkStyleInput,
        parseAgentInsertPagesInput,
        parseAgentPageImageInput,
        parseAgentPageLabelApplyRangeInput,
        parseAgentPageLabelSetLabelsInput,
        parseAgentSidebarTab,
        parseAgentViewModeInput,
        parseEmptyAgentActionInput,
    } = createDocumentWorkspaceAgentParsers({ totalPages });

    async function waitForAgentMutationStateSettled() {
        await nextTick();
        await nextTick();
    }

    function createSettledMutationRunner(
        applyMutation: (input: Record<string, unknown>, actionId: string) => object,
        settle: () => Promise<void> = waitForAgentMutationStateSettled,
    ) {
        return async (input: Record<string, unknown>, actionId: string) => {
            const snapshot = applyMutation(input, actionId);
            await settle();
            return snapshot;
        };
    }

    function createAgentActionResult(actionId: string, extra: object = {}): Record<string, unknown> {
        const payload = extra as Record<string, unknown>;
        return {
            ok: true,
            actionId,
            tabId,
            currentPage: currentPage.value,
            totalPages: totalPages.value,
            ...payload,
        };
    }

    function assertDocumentIdentityMatches(expected: IWorkspaceAgentCommandContext['documentIdentity'], allowRevisionChange: boolean) {
        if (!expected) {
            return;
        }

        const current = documentIdentity.value;
        const matches = allowRevisionChange
            ? current?.documentRef === expected.documentRef
            : current?.documentRef === expected.documentRef && current.token === expected.token;
        if (!matches) {
            throw new Error('Agent command target document changed.');
        }
    }

    function assertAgentCommandContext(
        context: IWorkspaceAgentCommandContext | undefined,
        policy?: IAgentActionExecutionPolicy,
        allowRevisionChange = false,
    ) {
        if (!context) {
            return;
        }

        if (context.signal.aborted) {
            throw createAgentCommandAbortError();
        }
        if (policy?.cancelsOnDocumentChange === false) {
            return;
        }
        context.assertCurrentDocument({ allowRevisionChange });
        assertDocumentIdentityMatches(context.documentIdentity, allowRevisionChange);
    }

    // An operation refused, canceled or failed did not change the pages, so
    // the agent is told so rather than shown success.
    async function runPdfPageOperationAgentAction(
        run: () => Promise<{ completed: boolean } & object>,
        context?: IWorkspaceAgentCommandContext,
    ) {
        if (isDjvuMode.value) {
            return {
                ok: false,
                blocked: true,
                reason: 'djvu-page-operations-disabled',
                requiredAction: 'page_ops.convert_to_pdf',
            };
        }
        context?.assertCurrentDocument();
        const { completed, ...result } = await run();
        if (!completed) {
            throw new Error('The page operation did not complete.');
        }
        return result;
    }

    const documentBusyAgentResult = {
        ok: false,
        blocked: true,
        reason: 'document-busy',
        retryable: true,
    } as const;

    async function runPageLabelMutationAfterSettled(apply: () => Record<string, unknown>, context?: IWorkspaceAgentCommandContext) {
        await whenPageLabelsSettled?.();
        context?.assertCurrentDocument();
        if (isMutationLocked.value) {
            return documentBusyAgentResult;
        }
        const snapshot = apply();
        await nextTick();
        return snapshot;
    }

    const agentActionHandlers = createAgentActionHandlerRegistry([
        {
            ids: ['ui.open_sidebar_tab'],
            parse: parseAgentSidebarTab,
            async run(nextTab: TWorkspaceAgentSidebarTab) {
                if (nextTab === 'text') {
                    options.showTextReview.value = true;
                    await nextTick();
                    return { showSidebar: showSidebar.value, sidebarTab: sidebarTab.value, showTextReview: true };
                }
                showSidebar.value = true;
                sidebarTab.value = nextTab;
                await nextTick();
                return {
                    showSidebar: showSidebar.value,
                    sidebarTab: sidebarTab.value,
                };
            },
        },
        {
            ids: ['ui.toggle_sidebar'],
            parse: parseEmptyAgentActionInput,
            async run() {
                showSidebar.value = !showSidebar.value;
                await nextTick();
                return { showSidebar: showSidebar.value };
            },
        },
        {
            ids: ['ui.close_popups'],
            parse: parseEmptyAgentActionInput,
            async run() {
                closeAllDropdowns();
                await nextTick();
                return {};
            },
        },
        {
            ids: ['ocr.open_popup'],
            parse: parseEmptyAgentActionInput,
            async run() {
                handleDropdownOpen('ocr', true);
                await nextTick();
                return { ocrPopupOpen: ocrPopupOpen.value };
            },
        },
        {
            ids: ['ocr.status'],
            parse: parseEmptyAgentActionInput,
            run: () => ({
                ocrPopupOpen: ocrPopupOpen.value,
                ocr: {
                    ...ocr.getAgentOcrSnapshot(),
                    isOpen: ocrPopupOpen.value,
                },
            }),
        },
        {
            ids: ['ocr.start'],
            policy: { mutatesDocument: true },
            parse: getAgentOcrRunOptions,
            async run(runOptions: IAgentOcrRunOptions, _actionId, context) {
                if (runOptions.open !== false) {
                    handleDropdownOpen('ocr', true);
                }
                await nextTick();
                context?.assertCurrentDocument();
                return ocr.runOcrForAgent(
                    runOptions,
                    context && {
                        signal: context.signal,
                        assertCurrentDocument: () => context.assertCurrentDocument(),
                        ...(context.recordDocumentCommit ? { recordDocumentCommit: context.recordDocumentCommit } : {}),
                    },
                );
            },
        },
        {
            ids: ['ocr.cancel'],
            // Cancelling the job that holds the document is what the lock leaves open.
            policy: { mutatesDocument: true, refusedWhileMutationLocked: false },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                context?.assertCurrentDocument();
                return ocr.cancelOcrForAgent();
            },
        },
        {
            ids: ['document.capture_page_image', 'document.screenshot_page'],
            parse: parseAgentPageImageInput,
            run: (captureInput: Record<string, unknown>, actionId, context) =>
                captureAgentPageImage(captureInput, actionId, () => context?.assertCurrentDocument(), context?.signal),
        },
        {
            ids: ['document.read_opening_page', 'document.opening_page', 'opening_page.read'],
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                await whenOpeningPageSettled?.();
                context?.assertCurrentDocument();
                return createAgentOpeningPageSnapshot();
            },
        },
        {
            ids: ['document.set_opening_page', 'opening_page.set'],
            policy: { mutatesDocument: true },
            parse: parseAgentOpeningPageSetInput,
            async run(targetOpeningPage: number | null, _actionId, context) {
                await whenOpeningPageSettled?.();
                context?.assertCurrentDocument();
                if (isDjvuMode.value) {
                    return {
                        ok: false,
                        blocked: true,
                        reason: 'djvu-opening-page-unsupported',
                        requiredAction: 'page_ops.convert_to_pdf',
                    };
                }
                if (isMutationLocked.value) {
                    return documentBusyAgentResult;
                }
                if (!handleOpeningPageUpdate) {
                    throw new Error('Opening page updates are unavailable for this document.');
                }
                const previousOpeningPage = openingPage?.value ?? null;
                const previousEffectiveOpeningPage = totalPages.value > 0 ? (previousOpeningPage ?? 1) : null;
                const changed = handleOpeningPageUpdate(targetOpeningPage);
                await waitForAgentMutationStateSettled();
                return {
                    changed,
                    previousOpeningPage,
                    previousEffectiveOpeningPage,
                    ...createAgentOpeningPageSnapshot(),
                };
            },
        },
        {
            ids: ['document.clear_opening_page', 'document.reset_opening_page', 'opening_page.clear'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                await whenOpeningPageSettled?.();
                context?.assertCurrentDocument();
                if (isDjvuMode.value) {
                    return {
                        ok: false,
                        blocked: true,
                        reason: 'djvu-opening-page-unsupported',
                        requiredAction: 'page_ops.convert_to_pdf',
                    };
                }
                if (isMutationLocked.value) {
                    return documentBusyAgentResult;
                }
                if (!handleOpeningPageUpdate) {
                    throw new Error('Opening page updates are unavailable for this document.');
                }
                const previousOpeningPage = openingPage?.value ?? null;
                const previousEffectiveOpeningPage = totalPages.value > 0 ? (previousOpeningPage ?? 1) : null;
                const changed = handleOpeningPageUpdate(null);
                await waitForAgentMutationStateSettled();
                return {
                    changed,
                    previousOpeningPage,
                    previousEffectiveOpeningPage,
                    ...createAgentOpeningPageSnapshot(),
                };
            },
        },
        {
            ids: ['page_labels.read', 'page_numbering.read'],
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                await whenPageLabelsSettled?.();
                context?.assertCurrentDocument();
                return createAgentPageLabelSnapshot();
            },
        },
        {
            ids: ['page_labels.preview', 'page_numbering.preview'],
            parse: parseAgentActionInput,
            async run(planInput: Record<string, unknown>, actionId, context) {
                await whenPageLabelsSettled?.();
                context?.assertCurrentDocument();
                return previewAgentPageLabelPlan(planInput, actionId);
            },
        },
        {
            ids: ['page_labels.apply_plan', 'page_numbering.apply_plan'],
            policy: { mutatesDocument: true },
            async parse(planInput: Record<string, unknown>, actionId, context, dryRun) {
                if (dryRun) {
                    await whenPageLabelsSettled?.();
                    context?.assertCurrentDocument();
                    previewAgentPageLabelPlan(planInput, actionId);
                }
                return parseAgentActionInput(planInput);
            },
            run: (planInput: Record<string, unknown>, actionId, context) =>
                runPageLabelMutationAfterSettled(() => applyAgentPageLabelPlan(planInput, actionId), context),
        },
        {
            ids: ['page_labels.set_ranges', 'page_numbering.set_ranges'],
            policy: { mutatesDocument: true },
            parse: (input, actionId) => getAgentPageLabelRangesInput(input, actionId),
            run: (ranges: ReturnType<typeof getAgentPageLabelRangesInput>, _actionId, context) =>
                runPageLabelMutationAfterSettled(() => updateAgentPageLabelRanges(ranges), context),
        },
        {
            ids: ['page_labels.apply_range', 'page_numbering.apply_range'],
            policy: { mutatesDocument: true },
            parse: parseAgentPageLabelApplyRangeInput,
            run: (rangeInput: Record<string, unknown>, actionId, context) =>
                runPageLabelMutationAfterSettled(() => applyAgentPageLabelsToRange(rangeInput, actionId), context),
        },
        {
            ids: ['page_labels.set_labels', 'page_numbering.set_labels'],
            policy: { mutatesDocument: true },
            parse: parseAgentPageLabelSetLabelsInput,
            run: (labelsInput: Record<string, unknown>, actionId, context) =>
                runPageLabelMutationAfterSettled(() => setAgentPageLabels(labelsInput, actionId), context),
        },
        {
            ids: ['page_labels.clear', 'page_numbering.clear'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run() {
                const snapshot = updateAgentPageLabelRanges([
                    {
                        startPage: 1,
                        style: 'D',
                        prefix: '',
                        startNumber: 1,
                    },
                ]);
                await nextTick();
                return snapshot;
            },
        },
        {
            ids: ['bookmarks.read', 'toc.read'],
            parse: parseEmptyAgentActionInput,
            run: () => createAgentBookmarkSnapshot(),
        },
        {
            ids: ['bookmarks.preview_tree', 'toc.preview_tree'],
            parse: parseAgentActionInput,
            async run(input: Record<string, unknown>, actionId, context) {
                await waitForDocumentOpenSettled();
                context?.assertCurrentDocument();
                return previewAgentBookmarkPlan(input, actionId);
            },
        },
        {
            ids: ['bookmarks.apply_plan', 'toc.apply_plan'],
            policy: { mutatesDocument: true },
            parse: parseAgentActionInput,
            async run(planInput: Record<string, unknown>, actionId, context) {
                await waitForDocumentOpenSettled();
                context?.assertCurrentDocument();
                const snapshot = applyAgentBookmarkPlan(planInput, actionId);
                await waitForAgentMutationStateSettled();
                return snapshot;
            },
        },
        {
            ids: ['bookmarks.set_tree', 'toc.set_tree'],
            policy: { mutatesDocument: true },
            parse: parseAgentActionInput,
            async run(treeInput: Record<string, unknown>, actionId, context) {
                await waitForDocumentOpenSettled();
                context?.assertCurrentDocument();
                const snapshot = setAgentBookmarkTree(treeInput, actionId);
                await waitForAgentMutationStateSettled();
                return snapshot;
            },
        },
        {
            ids: ['bookmarks.add', 'toc.add'],
            policy: { mutatesDocument: true },
            parse: parseAgentActionInput,
            run: createSettledMutationRunner(addAgentBookmark),
        },
        {
            ids: ['bookmarks.add_batch', 'toc.add_batch'],
            policy: { mutatesDocument: true },
            parse: parseAgentBookmarkBatchInput,
            run: createSettledMutationRunner(addAgentBookmarks),
        },
        {
            ids: ['bookmarks.update', 'toc.update'],
            policy: { mutatesDocument: true },
            parse: parseAgentBookmarkPathInput,
            run: createSettledMutationRunner(updateAgentBookmark),
        },
        {
            ids: ['bookmarks.delete', 'toc.delete'],
            policy: { mutatesDocument: true },
            parse: parseAgentBookmarkPathInput,
            run: createSettledMutationRunner(deleteAgentBookmark),
        },
        {
            ids: ['bookmarks.delete_batch', 'toc.delete_batch'],
            policy: { mutatesDocument: true },
            parse: parseAgentBookmarkPathBatchInput,
            run: createSettledMutationRunner(deleteAgentBookmarks),
        },
        {
            ids: ['bookmarks.set_style', 'toc.set_style'],
            policy: { mutatesDocument: true },
            parse: parseAgentBookmarkStyleInput,
            run: createSettledMutationRunner(setAgentBookmarkStyle),
        },
        {
            ids: ['annotation.open_note'],
            parse: parseAgentAnnotationRef,
            async run(annotationInput: Record<string, unknown>) {
                const comment = findAgentAnnotationComment(annotationInput);
                if (!isNoteEligibleComment(comment)) {
                    throw new Error('This annotation does not support a separate note.');
                }
                handleOpenAnnotationNote(comment);
                return { comment: normalizeAgentAnnotationComment(comment) };
            },
        },
        {
            ids: ['annotation.focus'],
            parse: parseAgentAnnotationRef,
            async run(annotationInput: Record<string, unknown>) {
                const comment = findAgentAnnotationComment(annotationInput);
                await handleAnnotationFocusComment(comment);
                return { comment: normalizeAgentAnnotationComment(comment) };
            },
        },
        ...createDocumentAgentAnnotationNoteActions({
            findAgentAnnotationComment,
            handleOpenAnnotationNote,
            normalizeAgentAnnotationComment,
            pdfViewerRef,
            persistAnnotationNote,
            sortedAnnotationNoteWindows,
            updateAnnotationNoteText,
            updateTextMarkupColorWithHistory,
        }),
        {
            ids: ['annotation.delete'],
            policy: { mutatesDocument: true },
            parse: parseAgentAnnotationRef,
            async run(annotationInput: Record<string, unknown>, _actionId, context) {
                const comment = findAgentAnnotationComment(annotationInput);
                context?.assertCurrentDocument();
                const deleted = await handleDeleteAnnotationComment(comment);
                if (!deleted) {
                    throw new Error('Annotation could not be deleted.');
                }
                return { deletedStableKey: comment.stableKey };
            },
        },
        {
            ids: ['annotation.create_note', 'annotation.start_note_placement'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                context?.assertCurrentDocument();
                if (annotationTool.value !== 'note' && (await handleQuickNoteAction()) === false) {
                    return {
                        ok: false,
                        annotationTool: annotationTool.value,
                    };
                }
                return { annotationTool: annotationTool.value };
            },
        },
        {
            ids: ['annotation.create_note_at_point', 'annotation.place_note'],
            policy: { mutatesDocument: true },
            parse: getAgentPointNoteCreateOptions,
            async run(createOptions: ReturnType<typeof getAgentPointNoteCreateOptions>, _actionId, context) {
                context?.assertCurrentDocument();
                const result = await pdfViewerRef.value?.createPointNoteAnnotation({
                    ...createOptions,
                    pageNumber: requirePageNumber(createOptions.pageNumber),
                });
                if (!result) {
                    throw new Error('PDF viewer is not ready for annotation.create_note_at_point.');
                }
                // The viewer resolves once the store holds the note.
                context?.assertCurrentDocument();
                const markerRect = result.created ? patchLatestAgentPointNoteMarkerRect(createOptions) : null;
                return {
                    ...result,
                    markerRect,
                };
            },
        },
        {
            ids: ['annotation.select_tool', 'annotation.set_tool'],
            parse: parseAgentAnnotationToolInput,
            async run(tool: TAnnotationTool) {
                if ((await handleAnnotationToolChange(tool)) === false) {
                    return {
                        ok: false,
                        annotationTool: annotationTool.value,
                    };
                }
                return { annotationTool: annotationTool.value };
            },
        },
        {
            ids: ['annotation.create_text_markup', 'annotation.mark_text'],
            policy: { mutatesDocument: true },
            parse: getAgentTextMarkupCreateOptions,
            async run(createOptions: ReturnType<typeof getAgentTextMarkupCreateOptions>, _actionId, context) {
                context?.assertCurrentDocument();
                const result = await pdfViewerRef.value?.createTextMarkupFromText({
                    ...createOptions,
                    pageNumber: requirePageNumber(createOptions.pageNumber),
                });
                if (!result) {
                    throw new Error('PDF viewer is not ready for annotation.create_text_markup.');
                }
                return { ...result };
            },
        },
        {
            ids: ['annotation.create_shape', 'annotation.draw_shape'],
            policy: { mutatesDocument: true },
            parse: getAgentShapeCreateOptions,
            async run(createOptions: ReturnType<typeof getAgentShapeCreateOptions>, _actionId, context) {
                context?.assertCurrentDocument();
                const result = await pdfViewerRef.value?.createShapeAnnotation({
                    ...createOptions,
                    pageNumber: requirePageNumber(createOptions.pageNumber),
                });
                if (!result) {
                    throw new Error('PDF viewer is not ready for annotation.create_shape.');
                }
                return {
                    ...result,
                    shape: result.shape ? normalizeAgentAnnotationComment(result.shape) : null,
                };
            },
        },
        {
            ids: ['file.save'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                await waitForAgentMutationStateSettled();
                context?.assertCurrentDocument();
                const hadPendingSave = canSave.value;
                const saveSucceeded = !hadPendingSave || (await handleSave(context?.recordDocumentCommit));
                await waitForAgentMutationStateSettled();
                if (!saveSucceeded) {
                    throw new Error(
                        `Save did not complete; EVB Viewer still reports pending changes. ${JSON.stringify({
                            annotationDirty: annotationDirty.value,
                            bookmarksDirty: bookmarksDirty.value,
                            canSave: canSave.value,
                            openingPageDirty: openingPageDirty?.value === true,
                            pageLabelsDirty: pageLabelsDirty.value,
                        })}`,
                    );
                }
                return {
                    saved: hadPendingSave,
                    canSave: canSave.value,
                    pendingChangesAfterSave: canSave.value,
                    workingCopyPath: workingCopyPath.value,
                    originalPath: originalPath.value,
                };
            },
        },
        {
            ids: ['file.save_as'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                context?.assertCurrentDocument();
                if (!(await handleSaveAs())) {
                    throw new Error('Save As did not complete.');
                }
                return {};
            },
        },
        ...createDocumentAgentFilePageHistoryActions({
            canRedo,
            canSave,
            canUndo,
            handleCropPages,
            handleOptimizePdfForInteraction,
            handleRedo,
            handleRemoveCrop,
            handleRepairSave,
            handleUndo,
            originalPath,
            runPdfPageOperationAgentAction,
            totalPages,
            waitForAgentMutationStateSettled,
            workingCopyPath,
        }),
        {
            ids: ['file.print'],
            parse: parseEmptyAgentActionInput,
            run() {
                handlePrint();
                return {};
            },
        },
        {
            ids: ['file.print_current_page'],
            parse: parseEmptyAgentActionInput,
            async run() {
                await handlePrintCurrentPage();
                return {};
            },
        },
        {
            ids: ['export.docx'],
            policy: { refusedWhileMutationLocked: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                context?.assertCurrentDocument();
                await handleExportDocx();
                return {};
            },
        },
        {
            ids: ['export.images'],
            policy: { refusedWhileMutationLocked: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                context?.assertCurrentDocument();
                await handleExportImages();
                return {};
            },
        },
        {
            ids: ['export.multi_page_tiff'],
            policy: { refusedWhileMutationLocked: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                context?.assertCurrentDocument();
                await handleExportMultiPageTiff();
                return {};
            },
        },
        {
            ids: ['view.zoom_in'],
            parse: parseEmptyAgentActionInput,
            run() {
                handleZoomIn();
                return { zoom: zoom.value };
            },
        },
        {
            ids: ['view.zoom_out'],
            parse: parseEmptyAgentActionInput,
            run() {
                handleZoomOut();
                return { zoom: zoom.value };
            },
        },
        {
            ids: ['view.fit_width'],
            parse: parseEmptyAgentActionInput,
            run() {
                handleFitMode('width');
                return { fitMode: fitMode.value };
            },
        },
        {
            ids: ['view.fit_height'],
            parse: parseEmptyAgentActionInput,
            run() {
                handleFitMode('height');
                return { fitMode: fitMode.value };
            },
        },
        {
            ids: ['view.actual_size'],
            parse: parseEmptyAgentActionInput,
            run() {
                handleActualSize();
                return { zoom: zoom.value };
            },
        },
        {
            ids: ['view.toggle_continuous_scroll'],
            parse: parseEmptyAgentActionInput,
            run() {
                if (!viewerCapabilities.value.continuousScroll) {
                    return {
                        ok: false,
                        unsupported: true,
                        reason: 'viewer-capability-unsupported',
                        capability: 'continuousScroll',
                    };
                }
                continuousScroll.value = !continuousScroll.value;
                return { continuousScroll: continuousScroll.value };
            },
        },
        {
            ids: ['view.set_mode'],
            parse: parseAgentViewModeInput,
            run(mode: ReturnType<typeof parseAgentViewModeInput>) {
                if (!viewerCapabilities.value.viewMode) {
                    return {
                        ok: false,
                        unsupported: true,
                        reason: 'viewer-capability-unsupported',
                        capability: 'viewMode',
                    };
                }
                viewMode.value = mode;
                return { viewMode: viewMode.value };
            },
        },
        {
            ids: ['page_ops.delete_selected'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                return runPdfPageOperationAgentAction(async () => {
                    const selection = getSelectedPagePayload();
                    return {
                        completed: await pageOpsDelete(
                            selection,
                            totalPages.value,
                            ...(context?.recordDocumentCommit ? [context.recordDocumentCommit] : []),
                        ),
                        ...describeSelectedPagePayload(selection),
                    };
                }, context);
            },
        },
        {
            ids: ['page_ops.extract_selected'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                return runPdfPageOperationAgentAction(async () => {
                    const selection = getSelectedPagePayload();
                    return {
                        completed: await pageOpsExtract(selection),
                        ...describeSelectedPagePayload(selection),
                    };
                }, context);
            },
        },
        {
            ids: ['page_ops.rotate_cw_selected'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                return runPdfPageOperationAgentAction(async () => {
                    const selection = getSelectedPagePayload();
                    return {
                        completed: await handlePageRotate(
                            selection,
                            90,
                            ...(context?.recordDocumentCommit ? [context.recordDocumentCommit] : []),
                        ),
                        ...describeSelectedPagePayload(selection),
                    };
                }, context);
            },
        },
        {
            ids: ['page_ops.rotate_ccw_selected'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                return runPdfPageOperationAgentAction(async () => {
                    const selection = getSelectedPagePayload();
                    return {
                        completed: await handlePageRotate(
                            selection,
                            270,
                            ...(context?.recordDocumentCommit ? [context.recordDocumentCommit] : []),
                        ),
                        ...describeSelectedPagePayload(selection),
                    };
                }, context);
            },
        },
        {
            ids: ['page_ops.insert_pages'],
            policy: { mutatesDocument: true },
            parse: parseAgentInsertPagesInput,
            async run(afterPage: number, _actionId, context) {
                return runPdfPageOperationAgentAction(async () => {
                    return {
                        completed: await pageOpsInsert(
                            totalPages.value,
                            afterPage,
                            ...(context?.recordDocumentCommit ? [context.recordDocumentCommit] : []),
                        ),
                    };
                }, context);
            },
        },
        {
            ids: ['page_ops.convert_to_pdf'],
            policy: { mutatesDocument: true },
            parse: parseEmptyAgentActionInput,
            async run(_input, _actionId, context) {
                context?.assertCurrentDocument();
                if (isDjvuMode.value) {
                    openConvertDialog();
                } else {
                    await handleOpenFileFromUi();
                }
                return { showConvertDialog: showConvertDialog.value };
            },
        },
    ]);

    async function runAgentAction(
        actionId: string,
        input: Record<string, unknown> | undefined = {},
        actionOptions: { dryRun?: boolean } = {},
        context?: IWorkspaceAgentCommandContext,
    ): Promise<Record<string, unknown>> {
        assertAgentCommandContext(context);
        if (!isRecord(input)) {
            throw new Error('Agent action input must be an object.');
        }
        const handler = agentActionHandlers[actionId];
        if (!handler) {
            throw new Error(`Unsupported EVB agent action: ${actionId}`);
        }
        const guardedContext = context && {
            ...context,
            assertCurrentDocument: () => assertAgentCommandContext(context, handler.policy),
        };
        const parsedAction = await handler.parse(input, actionId, guardedContext, Boolean(actionOptions.dryRun));
        assertAgentCommandContext(context, parsedAction.policy);
        // A job owns the document (OCR, DjVu conversion, a long export): the change is refused, as the toolbar refuses it.
        // Calling export.docx while a DOCX export is already running cancels that export instead of starting a new job.
        if (
            parsedAction.policy.refusedWhileMutationLocked &&
            isMutationLocked.value &&
            !(actionId === 'export.docx' && isExportingDocx?.value)
        ) {
            return createAgentActionResult(actionId, documentBusyAgentResult);
        }
        if (actionOptions.dryRun) {
            return createAgentActionResult(actionId, {
                dryRun: true,
                wouldRun: true,
            });
        }

        const result = await parsedAction.run(guardedContext);
        assertAgentCommandContext(context, parsedAction.policy, parsedAction.policy.mutatesDocument);
        return createAgentActionResult(actionId, result);
    }

    async function readAgentResource(uri: string, context?: IWorkspaceAgentCommandContext): Promise<Record<string, unknown>> {
        assertAgentCommandContext(context);
        const result = await readDocumentAgentResource(uri);
        assertAgentCommandContext(context);
        return result;
    }

    return {
        runAgentAction,
        readAgentResource,
    };
};

export const useDocumentWorkspaceAgent = (
    document: TDocumentContext,
    viewContext: TDocumentViewContext,
    waitForDocumentOpenSettled: () => Promise<void>,
) => {
    const { t } = useTypedI18n();
    const viewerCapabilities = computed(() => document.viewerCapabilities.value ?? createDefaultWorkspaceViewerCapabilities());

    return createDocumentWorkspaceAgent({
        ...document.annotations,
        ...document.metadata.bookmarkState,
        ...document.metadata.pageLabelState,
        ...document.metadata.openingPageState,
        ...document.save,
        ...document.history,
        ...viewContext.view,
        ...document.file,
        ...viewContext.viewerDefaults,
        ...viewContext.annotationActions,
        ...viewContext.annotationToolState,
        ...viewContext.djvuProjection,
        ...document.exportWorkflow,
        ...viewContext.navigation,
        ...viewContext.fileOps,
        ...viewContext.pageOps,
        ...viewContext.print,
        documentIdentity: document.file.documentRevisionInfo,
        isExportingDocx: document.docx.isExportingDocx,
        isMutationLocked: document.isMutationLocked,
        viewerCapabilities,
        ocr: document.ocr,
        tabId: viewContext.tabId,
        t,
        waitForDocumentOpenSettled,
    });
};
