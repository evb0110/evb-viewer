import type {Ref} from 'vue';
import {tryOnScopeDispose} from '@vueuse/core';
import {useDocumentTransitions} from '@app/modules/workspace-shell/composables/useDocumentTransitions';
import type {IDocumentTransitionDeps} from '@app/modules/workspace-shell/composables/useDocumentTransitions';
import type {TDocumentRef} from '@contracts/documentRef';
import type {useMetadataSession} from '@app/modules/workspace-shell/composables/useMetadataSession';
import type {IPdfSourceJob, TPdfDocumentAnnotations} from '@app/modules/pdf-viewer/public';
import type {IDocumentRevisionInfo, TDocumentRevisionToken} from '@contracts/documentRevision';
import {getDocumentFilesCapability} from '@app/utils/platformDocuments';
import {getOcrCapability} from '@app/utils/getOcrCapability';
import {getSearchCapability} from '@app/utils/getSearchCapability';
import {isStaleRevisionError} from '@contracts/documentMutationErrors';
import type {IOcrSearchablePdfResult} from '@app/utils/ocr/ocrTypes';
import {BrowserLogger} from '@app/utils/browserLogger';
import {useOcrPopupPresenter} from '@app/modules/ocr-panel/public/runtime';
import {useFailureToast} from '@app/composables/useFailureToast';
import {getFailureReceipt} from '@contracts/diagnostics/failureReceipt';
import type {TDocumentOperationKind} from '@app/types/documentOperationKind';
import type {TDocumentViews} from '@app/modules/workspace-shell/document-sessions/createDocumentViews';
import {prepareDocumentViewsForRevisionSwap} from '@app/modules/workspace-shell/document-sessions/prepareDocumentViewsForRevisionSwap';

interface IOcrCompletePayload extends IOcrSearchablePdfResult {
    sourceWorkingCopyPath: TDocumentRef;
}

interface IWorkspaceDocumentLifecycleEffectsOptions extends Omit<
    IDocumentTransitionDeps,
    | 'bookmarkItems'
    | 'bookmarksDirty'
    | 'bookmarkEditMode'
    | 'pageLabels'
    | 'pageLabelRanges'
    | 'pageLabelsDirty'
    | 'consumePreservedSourceReloadMetadata'
> {
    documentAnnotations: TPdfDocumentAnnotations;
    metadata: ReturnType<typeof useMetadataSession>;
    documentRevisionInfo: Ref<IDocumentRevisionInfo | null>;
    documentRevisionToken: Ref<TDocumentRevisionToken | null>;
    /** OCR rewrites the document under every view of it; each keeps its page. */
    views: Pick<TDocumentViews, 'viewPorts' | 'prepareReload'>;
    totalPages: Readonly<Ref<number>>;
    /** The page OCR's current-page range means: the page of the view whose toolbar shows the run. */
    ocrCurrentPage: () => number;
    /** A save, history step, export or page operation holds the document. */
    isBusy: Ref<boolean>;
    clearOcrCache: (path: TDocumentRef) => void;
    ensureHistoryBaselineForMutation: () => Promise<boolean>;
    /** Resolves to the published revision's job, or null when nothing was published. */
    reloadWorkingCopyIntoHistory: () => Promise<IPdfSourceJob | null>;
    runWithDocumentOperationLease?: <T>(kind: TDocumentOperationKind, operation: () => Promise<T>) => Promise<T>;
}

export const useWorkspaceDocumentLifecycleEffects = (options: IWorkspaceDocumentLifecycleEffectsOptions) => {
    const {
        documentRevisionInfo,
        documentRevisionToken,
        views,
        pdfSrc,
        totalPages,
        workingCopyPath,
        pdfError,
        clearViews,
        annotationComments,
        annotationActiveCommentStableKey,
        annotationEditorState,
        metadata,
        resetAnnotationTracking,
        resetSearchCache,
        closeSearch,
        closeContextMenus,
        closeAllAnnotationNotes,
        clearOcrCache,
        ensureHistoryBaselineForMutation,
        reloadWorkingCopyIntoHistory,
        runWithDocumentOperationLease,
    } = options;

    const {
        bookmarkState: {bookmarkItems, bookmarksDirty, bookmarkEditMode},
        pageLabelState: {pageLabels, pageLabelRanges, pageLabelsDirty},
        consumePreservedSourceReloadMetadata,
    } = metadata;

    const documentFiles = getDocumentFilesCapability();
    const {t} = useTypedI18n();
    const toast = useToast();
    const {presentFailureToast} = useFailureToast();
    let revisionRefreshRequestId = 0;

    function hasCurrentRevisionForPath(path: TDocumentRef) {
        return workingCopyPath.value === path && documentRevisionInfo.value?.documentRef === path && documentRevisionToken.value !== null;
    }

    async function refreshDocumentRevision(path: TDocumentRef): Promise<boolean> {
        const requestId = ++revisionRefreshRequestId;
        try {
            const revision = await documentFiles.getDocumentRevision(path);
            if (requestId === revisionRefreshRequestId && workingCopyPath.value === path) {
                documentRevisionInfo.value = revision;
                return true;
            }
            // A replace can publish the new revision through the event channel
            // while this read is in flight. That event is authoritative; do
            // not reject an otherwise valid OCR apply merely because this
            // superseded read lost the race.
            return hasCurrentRevisionForPath(path);
        } catch {
            if (requestId === revisionRefreshRequestId && workingCopyPath.value === path) {
                documentRevisionInfo.value = null;
            }
            return hasCurrentRevisionForPath(path);
        }
    }

    watch(
        workingCopyPath,
        (path) => {
            revisionRefreshRequestId += 1;
            const preparedRevision = documentRevisionInfo.value;
            const preservesPreparedRevision =
                path !== null && preparedRevision?.documentRef === path && documentRevisionToken.value === preparedRevision.token;
            if (preservesPreparedRevision) {
                return;
            }
            documentRevisionInfo.value = null;
            if (path) {
                void refreshDocumentRevision(path);
            }
        },
        {immediate: true},
    );

    const unsubscribeDocumentRevision = documentFiles.onDocumentRevisionChanged((event) => {
        if (event.documentRef !== workingCopyPath.value) {
            return;
        }
        revisionRefreshRequestId += 1;
        documentRevisionInfo.value = event;
    });

    tryOnScopeDispose(() => {
        unsubscribeDocumentRevision();
    });

    const {resetDocumentPresentation} = useDocumentTransitions({
        pdfSrc,
        workingCopyPath,
        pdfError,
        clearViews,
        annotationComments,
        annotationActiveCommentStableKey,
        annotationEditorState,
        bookmarkItems,
        bookmarksDirty,
        bookmarkEditMode,
        pageLabels,
        pageLabelRanges,
        pageLabelsDirty,
        resetAnnotationTracking,
        resetSearchCache,
        closeSearch,
        closeContextMenus,
        closeAllAnnotationNotes,
        consumePreservedSourceReloadMetadata,
    });

    async function acknowledgeOcrResultFile(payload: IOcrCompletePayload) {
        if (!payload.requiresCleanupAck) {
            return;
        }
        try {
            const result = await getOcrCapability().acknowledgeResultFile(
                payload.requestId,
                payload.pdfPath,
                payload.sourceWorkingCopyPath,
                payload.sourceDocumentRevisionToken,
            );
            if (!result.cleaned && result.error) {
                BrowserLogger.warn('ocr', 'OCR cleanup acknowledgement was rejected', {
                    requestId: payload.requestId,
                    path: payload.pdfPath,
                    error: result.error,
                });
            }
        } catch (error) {
            BrowserLogger.warn('ocr', 'Failed to acknowledge OCR temp result file', {
                requestId: payload.requestId,
                path: payload.pdfPath,
                error,
            });
        }
    }

    async function replaceOcrWorkingCopy(payload: IOcrCompletePayload, onCommitted?: (revision: TDocumentRevisionToken) => void) {
        try {
            if (workingCopyPath.value !== payload.sourceWorkingCopyPath) {
                return null;
            }
            clearOcrCache(payload.sourceWorkingCopyPath);
            resetSearchCache();
            if (!(await ensureHistoryBaselineForMutation())) {
                throw new Error('Failed to prime OCR history before applying searchable PDF result');
            }
            if (workingCopyPath.value !== payload.sourceWorkingCopyPath) {
                return null;
            }
            await documentFiles.replaceWorkingCopyFromPath(payload.sourceWorkingCopyPath, payload.pdfPath, {
                expectedDocumentRevisionToken: payload.sourceDocumentRevisionToken,
            });
            if (workingCopyPath.value !== payload.sourceWorkingCopyPath) {
                return null;
            }
            if (!(await refreshDocumentRevision(payload.sourceWorkingCopyPath))) {
                throw new Error('Failed to refresh the working-copy revision after OCR apply');
            }
            if (documentRevisionToken.value !== null) {
                onCommitted?.(documentRevisionToken.value);
            }
            // The searchable PDF keeps every page's geometry: each view keeps
            // its picture and reading point while the text layers are rebuilt.
            if (documentRevisionToken.value !== null) {
                await prepareDocumentViewsForRevisionSwap(views, {
                    documentRevision: documentRevisionToken.value,
                    invalidatedPages: Array.from({length: totalPages.value}, (_, index) => index + 1),
                }).catch((error: unknown) => {
                    // The reload still opens the searchable PDF, only as a fresh open.
                    BrowserLogger.warn('ocr', 'Could not preserve the viewer surface for the OCR reload', {error});
                });
            }
            return await reloadWorkingCopyIntoHistory();
        } finally {
            await acknowledgeOcrResultFile(payload);
        }
    }

    async function applyOcrCompleteResult(
        payload: IOcrCompletePayload,
        onCommitted?: (revision: TDocumentRevisionToken) => void,
    ): Promise<boolean> {
        const warmupPageCountHint = totalPages.value > 0 ? totalPages.value : undefined;
        const applyReload = () =>
            metadata.runWithPreservedMetadataReload(
                async () => {
                    const job = await replaceOcrWorkingCopy(payload, onCommitted);
                    return job && {outcome: views.viewPorts.value.size ? await job.finished : null};
                },
                () => views.prepareReload(),
            );
        const result = runWithDocumentOperationLease ? await runWithDocumentOperationLease('ocr-apply', applyReload) : await applyReload();
        if (!result) {
            return false;
        }

        if (workingCopyPath.value !== payload.sourceWorkingCopyPath) {
            return false;
        }
        void getSearchCapability()
            .warmIndex(payload.sourceWorkingCopyPath, {...(warmupPageCountHint === undefined ? {} : {pageCount: warmupPageCountHint})})
            .catch((error: unknown) => {
                BrowserLogger.debug('pdf-search', 'Failed to prewarm search index after OCR', {
                    path: payload.sourceWorkingCopyPath,
                    pageCount: warmupPageCountHint,
                    error,
                });
            });
        // The searchable bytes are in history; a view that failed to show them shows its load failure.
        if (result.outcome?.status === 'failed') {
            BrowserLogger.warn('ocr', 'OCR result was applied but the view failed to load it', {error: result.outcome.error});
        } else {
            toast.add({
                color: 'success',
                title: t('ocr.complete'),
            });
        }
        return true;
    }

    async function handleOcrComplete(payload: IOcrCompletePayload, onCommitted?: (revision: TDocumentRevisionToken) => void) {
        try {
            return await applyOcrCompleteResult(payload, onCommitted);
        } catch (error) {
            if (isStaleRevisionError(error)) {
                await acknowledgeOcrResultFile(payload);
                const failure = BrowserLogger.error(
                    'ocr',
                    'OCR result could not be applied because the document changed',
                    error,
                    getFailureReceipt(error) ?? {code: 'RENDERER_OCR_RUN_FAILED'},
                );
                presentFailureToast({
                    failure,
                    title: t('errors.ocr.changedReload'),
                });
                return false;
            }
            const failure = BrowserLogger.error(
                'ocr',
                'Failed to apply OCR result',
                {
                    requestId: payload.requestId,
                    sourceWorkingCopyPath: payload.sourceWorkingCopyPath,
                    pdfPath: payload.pdfPath,
                    error,
                },
                {code: 'RENDERER_OCR_RUN_FAILED'},
            );
            presentFailureToast({
                failure,
                title: t('errors.ocr.createSearchablePdf'),
            });
            return false;
        }
    }

    // The document's OCR run: views show it, none of them owns it.
    const ocr = useOcrPopupPresenter({
        context: {
            currentPage: options.ocrCurrentPage,
            totalPages,
            workingCopyPath,
            busy: options.isBusy,
        },
        applyResult: handleOcrComplete,
    });

    return {
        ocr,
        resetDocumentPresentation,
    };
};
