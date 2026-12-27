import type { IPdfNativeMutationSet } from '@contracts/electronApiDocuments';
import { consumeNativePdfMutationProjection } from '@app/modules/workspace-shell/composables/consumeNativePdfMutationProjection';
import type { Ref } from 'vue';
import { tryOnScopeDispose } from '@vueuse/core';
import { useDocumentTransitions } from '@app/modules/workspace-shell/composables/useDocumentTransitions';
import type { IDocumentTransitionDeps } from '@app/modules/workspace-shell/composables/useDocumentTransitions';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IPdfConformanceProfile } from '@contracts/pdfConformance';
import type { IPdfDocument } from '@app/types/pdfDocument';
import type { useMetadataSession } from '@app/modules/workspace-shell/composables/useMetadataSession';
import type { IPdfSourceJob } from '@app/modules/pdf-viewer/public/documentSession';
import type { TPdfDocumentAnnotations } from '@app/modules/pdf-viewer/public/annotations';
import type { IDocumentRevisionInfo, TDocumentRevisionToken } from '@contracts/documentRevision';
import { getDocumentFilesCapability } from '@app/utils/platformDocuments';
import { getOcrCapability } from '@app/utils/getOcrCapability';
import { getSearchCapability } from '@app/utils/getSearchCapability';
import { isStaleRevisionError } from '@contracts/documentMutationErrors';
import type { IOcrSearchablePdfResult } from '@app/utils/ocr/ocrTypes';
import { BrowserLogger } from '@app/utils/browserLogger';
import { useOcrPopupPresenter } from '@app/modules/ocr-panel/public/runtime';
import { useFailureToast } from '@app/composables/useFailureToast';
import { getFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { TDocumentOperationKind } from '@app/types/documentOperationKind';
import type { TDocumentViews } from '@app/modules/workspace-shell/document-sessions/createDocumentViews';
import { prepareDocumentViewsForRevisionSwap } from '@app/modules/workspace-shell/document-sessions/prepareDocumentViewsForRevisionSwap';

export type TXfaFormNoticeKind = 'pure' | 'hybrid';

export interface IXfaFormNoticeFacts {
    hasXfa: boolean;
    hasAcroForm?: boolean;
    hasAcroFormFields?: boolean | null;
    needsRendering?: boolean | null;
}

/**
 * Classifies whether an open PDF should show an XFA notice using the structural
 * `hasXfa` fact. Forms without AcroForm `/Fields` or with `/NeedsRendering true`
 * are treated as pure XFA; forms with AcroForm fields are hybrid so the notice
 * does not claim visible AcroForm fields are missing.
 */
export function resolveXfaFormNoticeKind(facts: IXfaFormNoticeFacts | null | undefined): TXfaFormNoticeKind | null {
    if (!facts?.hasXfa) {
        return null;
    }
    if (facts.needsRendering === true) {
        return 'pure';
    }
    if (facts.hasAcroFormFields === false || facts.hasAcroForm === false) {
        return 'pure';
    }
    return 'hybrid';
}

interface IOcrCompletePayload extends IOcrSearchablePdfResult {
    sourceWorkingCopyPath: TDocumentRef;
    hasWarnings?: boolean;
}

interface IWorkspaceDocumentLifecycleEffectsOptions extends Omit<
    IDocumentTransitionDeps,
    | 'bookmarkItems'
    | 'bookmarksDirty'
    | 'bookmarkEditMode'
    | 'pageLabels'
    | 'pageLabelRanges'
    | 'pageLabelsDirty'
    | 'openingPage'
    | 'openingPageDirty'
    | 'consumePreservedSourceReloadMetadata'
> {
    documentAnnotations: TPdfDocumentAnnotations;
    metadata: ReturnType<typeof useMetadataSession>;
    documentRevisionInfo: Ref<IDocumentRevisionInfo | null>;
    documentRevisionToken: Readonly<Ref<TDocumentRevisionToken | null>>;
    pdfConformanceProfile?: Readonly<Ref<IPdfConformanceProfile | null>>;
    pdfDocument?: Readonly<Ref<IPdfDocument | null>>;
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
        bookmarkState: { bookmarkItems, bookmarksDirty, bookmarkEditMode },
        pageLabelState: { pageLabels, pageLabelRanges, pageLabelsDirty },
        openingPageState,
        consumePreservedSourceReloadMetadata,
    } = metadata;
    const openingPage = openingPageState?.openingPage;
    const openingPageDirty = openingPageState?.openingPageDirty;

    const documentFiles = getDocumentFilesCapability();
    const { t } = useTypedI18n();
    const toast = useToast();
    const { presentFailureToast, presentNoticeToast } = useFailureToast();
    let revisionRefreshRequestId = 0;
    let xfaNoticeSequence = 0;
    let noticedXfaWorkingCopyPath: TDocumentRef | null = null;
    let activeXfaNoticeToastId: string | null = null;

    function dismissActiveXfaNoticeToast() {
        if (activeXfaNoticeToastId !== null) {
            if (typeof toast.remove === 'function') {
                toast.remove(activeXfaNoticeToastId);
            }
            activeXfaNoticeToastId = null;
        }
    }

    function hasCurrentRevisionForPath(path: TDocumentRef) {
        return workingCopyPath.value === path && documentRevisionInfo.value?.documentRef === path;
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
            // A revision adopted with its working copy (an open or a Save As) is already current.
            if (path !== null && documentRevisionInfo.value?.documentRef === path) {
                return;
            }
            documentRevisionInfo.value = null;
            if (path) {
                void refreshDocumentRevision(path);
            }
        },
        { immediate: true },
    );

    watch(
        [workingCopyPath, () => options.pdfConformanceProfile?.value ?? null, () => options.pdfDocument?.value ?? null],
        ([path, profile, currentPdfDocument]) => {
            if (path !== noticedXfaWorkingCopyPath) {
                noticedXfaWorkingCopyPath = null;
                dismissActiveXfaNoticeToast();
            }
            if (!path || !profile?.hasXfa || noticedXfaWorkingCopyPath === path) {
                return;
            }
            if (options.pdfDocument && !currentPdfDocument) {
                return;
            }
            const noticeKind = resolveXfaFormNoticeKind(profile);
            if (!noticeKind) {
                return;
            }
            noticedXfaWorkingCopyPath = path;
            const toastId = `xfa-form-unsupported:${++xfaNoticeSequence}:${path}`;
            activeXfaNoticeToastId = toastId;
            presentNoticeToast({
                id: toastId,
                tone: 'warning',
                title: t('errors.file.xfaFormUnsupportedTitle'),
                description: t(
                    noticeKind === 'pure' ? 'errors.file.xfaFormUnsupportedDescription' : 'errors.file.xfaHybridFormUnsupportedDescription',
                ),
                duration: Number.POSITIVE_INFINITY,
                progress: false,
                onDismiss: () => {
                    if (activeXfaNoticeToastId === toastId) {
                        activeXfaNoticeToastId = null;
                    }
                },
            });
        },
        { immediate: true },
    );

    const unsubscribeDocumentRevision = documentFiles.onDocumentRevisionChanged((event) => {
        if (event.documentRef !== workingCopyPath.value) {
            return;
        }
        revisionRefreshRequestId += 1;
        documentRevisionInfo.value = event;
    });

    tryOnScopeDispose(() => {
        dismissActiveXfaNoticeToast();
        unsubscribeDocumentRevision();
    });

    const { resetDocumentPresentation } = useDocumentTransitions({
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
        ...(openingPage ? { openingPage } : {}),
        ...(openingPageDirty ? { openingPageDirty } : {}),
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

    async function replaceTextLayer(
        path: TDocumentRef,
        replace: () => Promise<void>,
        onCommitted?: (revision: TDocumentRevisionToken) => void,
    ) {
        if (workingCopyPath.value !== path) {
            return null;
        }
        clearOcrCache(path);
        resetSearchCache();
        if (!(await ensureHistoryBaselineForMutation())) {
            throw new Error('Failed to prime OCR history before applying searchable PDF result');
        }
        if (workingCopyPath.value !== path) {
            return null;
        }
        await replace();
        if (workingCopyPath.value !== path) {
            return null;
        }
        if (!(await refreshDocumentRevision(path))) {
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
                invalidatedPages: Array.from({ length: totalPages.value }, (_, index) => index + 1),
            }).catch((error: unknown) => {
                // The reload still opens the searchable PDF, only as a fresh open.
                BrowserLogger.warn('ocr', 'Could not preserve the viewer surface for the OCR reload', { error });
            });
        }
        return reloadWorkingCopyIntoHistory();
    }

    async function applyCorrection(
        prepareWorkingCopy: () => Promise<boolean>,
        path: TDocumentRef,
        revision: TDocumentRevisionToken,
        correction: NonNullable<IPdfNativeMutationSet['ocrCorrection']>,
    ) {
        const operation = async () => {
            if (workingCopyPath.value !== path || documentRevisionToken.value !== revision || !(await prepareWorkingCopy())) {
                return false;
            }
            // The annotation writer can advance the working revision under this lease.
            const preparedRevision = documentRevisionToken.value;
            return metadata.runWithPreservedMetadataReload(
                async () => {
                    const job = await replaceTextLayer(path, async () => {
                        await consumeNativePdfMutationProjection({
                            workingPath: path,
                            expectedDocumentRevisionToken: preparedRevision,
                            operation: 'replace',
                            projection: { mutations: { ocrCorrection: correction } },
                        });
                    });
                    if (!job) {
                        return false;
                    }
                    if (views.viewPorts.value.size) {
                        await job.finished;
                    }
                    return true;
                },
                () => views.prepareReload(),
            );
        };
        return runWithDocumentOperationLease ? runWithDocumentOperationLease('ocr-apply', operation) : operation();
    }

    async function applyOcrCompleteResult(
        payload: IOcrCompletePayload,
        onCommitted?: (revision: TDocumentRevisionToken) => void,
    ): Promise<boolean> {
        const warmupPageCountHint = totalPages.value > 0 ? totalPages.value : undefined;
        const applyReload = () =>
            metadata.runWithPreservedMetadataReload(
                async () => {
                    const job = await replaceTextLayer(
                        payload.sourceWorkingCopyPath,
                        async () => {
                            await documentFiles.replaceWorkingCopyFromPath(payload.sourceWorkingCopyPath, payload.pdfPath, {
                                expectedDocumentRevisionToken: payload.sourceDocumentRevisionToken,
                            });
                        },
                        onCommitted,
                    );
                    return job && { outcome: views.viewPorts.value.size ? await job.finished : null };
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
            .warmIndex(payload.sourceWorkingCopyPath, { ...(warmupPageCountHint === undefined ? {} : { pageCount: warmupPageCountHint }) })
            .catch((error: unknown) => {
                BrowserLogger.debug('pdf-search', 'Failed to prewarm search index after OCR', {
                    path: payload.sourceWorkingCopyPath,
                    pageCount: warmupPageCountHint,
                    error,
                });
            });
        // The searchable bytes are in history; a view that failed to show them shows its load failure.
        if (result.outcome?.status === 'failed') {
            BrowserLogger.warn('ocr', 'OCR result was applied but the view failed to load it', { error: result.outcome.error });
        } else if (!ocr.isDialogPresented.value) {
            toast.add(
                payload.hasWarnings
                    ? {
                          color: 'warning',
                          title: t('ocr.partialComplete'),
                      }
                    : {
                          color: 'success',
                          title: t('ocr.complete'),
                      },
            );
        }
        return true;
    }

    async function handleOcrComplete(payload: IOcrCompletePayload, onCommitted?: (revision: TDocumentRevisionToken) => void) {
        try {
            return await applyOcrCompleteResult(payload, onCommitted);
        } catch (error) {
            if (isStaleRevisionError(error)) {
                const failure = BrowserLogger.error(
                    'ocr',
                    'OCR result could not be applied because the document changed',
                    error,
                    getFailureReceipt(error) ?? { code: 'RENDERER_OCR_RUN_FAILED' },
                );
                presentFailureToast({
                    failure,
                    title: t('errors.ocr.documentChanged'),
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
                { code: 'RENDERER_OCR_RUN_FAILED' },
            );
            presentFailureToast({
                failure,
                title: t('errors.ocr.createSearchablePdf'),
            });
            return false;
        } finally {
            // The draft commit can reject before the working copy is replaced.
            await acknowledgeOcrResultFile(payload);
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
        applyCorrection,
        resetDocumentPresentation,
    };
};
