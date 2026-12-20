import type { TPenPressureResponse } from '@contracts/shared';
import { isAbortError } from '@contracts/isAbortError';
import type { ComputedRef, Ref } from 'vue';
import { normalizePdfAnnotationId } from '@app/utils/pdfAnnotationRefs';
import { readPdfDocumentOriginalAnnotations } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
import type { usePdfAppAnnotationHistory } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAppAnnotationHistory';
import {
    createPdfDocumentAnnotations,
    pdfDocumentAnnotationsKey,
    type IPdfDocumentAnnotationsView,
} from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import { usePdfShapeTool } from '@app/modules/pdf-viewer/tools/public';
import { updateAnnotationColor } from '@app/modules/pdf-viewer/annotations/updateAnnotationColor';
import { BrowserLogger } from '@app/utils/browserLogger';
import type {
    IAnnotationCommentSummary,
    IAnnotationMarkerRect,
    IAnnotationModifiedPayload,
    IAnnotationSettings,
    TAnnotationTool,
    TAnnotationSettingChange,
} from '@app/types/annotations';
import type { TPdfSource } from '@app/types/pdfUi';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { pageNumberToPageIndex, requirePageNumber, type TPageNumber } from '@contracts/pageNumbers';
import type { TPdfDocumentView } from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession';
import type { TPdfViewportSession } from '@app/modules/pdf-viewer/runtime/sessions/createPdfViewportSession';
import type { TPdfRenderingSession } from '@app/modules/pdf-viewer/runtime/sessions/createPdfRenderingSession';
import type { IAnnotationContextMenuPayload } from '@app/modules/pdf-viewer/engine/annotationContextMenuPayload';
import { isTouchContextMenuEvent } from '@app/utils/touchContextMenu';
import type {
    IAnnotationCreationFailureReport,
    TAnnotationCreationFailureReason,
    TAnnotationCreationOutcome,
} from '@app/modules/pdf-viewer/engine/annotations/annotationCreationOutcome';
import {
    asAnnotationId,
    isReadOnlyAnnotation,
    type ITextBoxEntity,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { usePdfViewerSaveTransaction } from '@app/modules/pdf-viewer/runtime/save/usePdfViewerSaveTransaction';
import {
    annotationEditorSurfaceKey,
    textMarkupStyle,
    usePdfAnnotationEditorSurface,
} from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { createPdfPagePointResolver } from '@app/modules/pdf-viewer/engine/annotations/pdf-page-point-resolver/createPdfPagePointResolver';
import { markerRectFromPoint } from '@app/modules/pdf-viewer/engine/annotations/pdf-page-point-resolver/markerRectFromPoint';
import { textNotePosition } from '@app/modules/pdf-viewer/engine/annotation-geometry/textNoteIconRect';
import { useAnnotationTextSelectionCache } from '@app/modules/pdf-viewer/runtime/annotations/useAnnotationTextSelectionCache';
import { createAnnotationSelectionLifecycle } from '@app/modules/pdf-viewer/runtime/annotations/createAnnotationSelectionLifecycle';
import {
    createPdfAnnotationSelectionMarkup,
    type ICreatePdfAnnotationSelectionMarkupRequest,
} from '@app/modules/pdf-viewer/runtime/annotations/createPdfAnnotationSelectionMarkup';
import { isNoteEligibleComment, isSelectionMarkupTool } from '@app/modules/pdf-viewer/engine/annotations/annotationRules';
import {
    createAnnotationCreationFailureReporter,
    emitCanonicalAnnotationOpenNote,
    findCanonicalAnnotationComment,
    sameStringSet,
} from '@app/modules/pdf-viewer/runtime/annotations/createPdfAnnotationSessionHelpers';
import { createPdfAnnotationStampImageResolver } from '@app/modules/pdf-viewer/runtime/annotations/createPdfAnnotationStampImageResolver';
import type { IPdfPage, IPdfAnnotation } from '@app/types/pdfDocument';
import {
    fitNativeTextBox,
    nativeAnnotationPaintIdentity,
    originalAnnotationPaintRef,
    prepareNativeTextBoxPagePaint,
    type IAcceptedNativeTextBox,
} from '@app/modules/pdf-viewer/runtime/save/nativeTextBoxMutations';
import { buildRangeFromPageText } from '@app/modules/pdf-viewer/engine/annotations/pdf-text-anchor-resolver/buildRangeFromPageText';
import { resolvePdfAnnotationSelectionGeometry } from '@app/modules/pdf-viewer/runtime/sessions/resolvePdfAnnotationSelectionGeometry';
import { resolvePdfAnnotationPreviewTextFromMarkerRects } from '@app/modules/pdf-viewer/engine/annotations/pdf-annotation-preview-text/resolvePdfAnnotationPreviewText';
import { findPdfPageContainer } from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import type {
    ICreateTextMarkupFromTextOptions,
    ICreateTextMarkupFromTextResult,
} from '@app/modules/pdf-viewer/runtime/contracts/pdfViewerExpose.types';
import type { IPdfPlacedImageFinalizePayload } from '@app/types/pdfImagePlacement';
import { unrotateAnnotationPlacementRect } from '@app/modules/pdf-viewer/engine/annotation-editor-geometry/annotationEditorGeometry';
import { preparePdfAnnotationRaster } from '@app/modules/pdf-viewer/runtime/annotations/preparePdfAnnotationRaster';
import { createAnnotationSelectionInteractionController } from '@app/modules/pdf-viewer/runtime/annotations/createAnnotationSelectionInteractionController';
import {
    captureCanonicalAnnotationRecovery,
    restoreCanonicalAnnotationRecovery,
    type ICanonicalAnnotationRecovery,
    type TAnnotationRecoveryDraftInput,
} from '@app/modules/pdf-viewer/annotations/domain/annotationRecovery';
export interface ICreatePdfAnnotationSessionOptions {
    document: TPdfDocumentView;
    viewport: TPdfViewportSession;
    rendering: TPdfRenderingSession;
    viewerContainer: Ref<HTMLElement | null>;
    originalPath: ComputedRef<string | null>;
    src: ComputedRef<TPdfSource | null>;
    sourcePdfData: ComputedRef<Uint8Array | null>;
    workingCopyPath: ComputedRef<string | null>;
    documentRevisionToken: ComputedRef<TDocumentRevisionToken | null>;
    isAnySaving: ComputedRef<boolean>;
    isActive: ComputedRef<boolean>;
    bufferPages: ComputedRef<number>;
    annotationTool: ComputedRef<TAnnotationTool>;
    viewRotation?: ComputedRef<0 | 90 | 180 | 270>;
    annotationCursorMode: ComputedRef<boolean>;
    annotationKeepActive: ComputedRef<boolean>;
    annotationSettings: ComputedRef<IAnnotationSettings | null>;
    authorName: ComputedRef<string | null | undefined>;
    penTabletMode?: ComputedRef<boolean>;
    penPressure?: ComputedRef<TPenPressureResponse>;
    clearPendingImagePlacement: () => void;
    emitAnnotationModified: (payload?: IAnnotationModifiedPayload) => void;
    emitAnnotationState: Parameters<typeof usePdfAppAnnotationHistory>[0]['emitAnnotationState'];
    emitAnnotationOpenNote: (comment: IAnnotationCommentSummary) => void;
    emitAnnotationContextMenu: (payload: IAnnotationContextMenuPayload) => void;
    emitAnnotationToolAutoReset: () => void;
    emitAnnotationToolCancel?: () => void;
    emitAnnotationSetting: (payload: TAnnotationSettingChange) => void;
    emitAnnotationCommentClick: (comment: IAnnotationCommentSummary) => void;
    reportAnnotationFailure?: (failure: IAnnotationCreationFailureReport) => void;
    emitShapeContextMenu: (payload: { shapeId: string; clientX: number; clientY: number }) => void;
}

const MARKUP_SUBTYPE_BY_ANNOTATION_TOOL: Partial<Record<TAnnotationTool, TMarkupSubtype>> = {
    highlight: 'Highlight',
    underline: 'Underline',
    strikethrough: 'StrikeOut',
    squiggly: 'Squiggly',
};

function subtypeForAnnotationTool(tool: TAnnotationTool): TMarkupSubtype {
    return MARKUP_SUBTYPE_BY_ANNOTATION_TOOL[tool] ?? 'Highlight';
}

export const createPdfAnnotationSession = (options: ICreatePdfAnnotationSessionOptions) => {
    const documentSession = options.document;
    const viewport = options.viewport;
    const rendering = options.rendering;
    // Every viewer of a workspace document edits the store its workspace
    // provides; a viewer used on its own keeps one of its own.
    const documentAnnotations =
        inject(pdfDocumentAnnotationsKey, null) ??
        createPdfDocumentAnnotations({
            workingCopyPath: options.workingCopyPath,
            source: options.src,
            documentRevisionToken: options.documentRevisionToken,
            isSaving: options.isAnySaving,
        });
    const appAnnotationHistory = documentAnnotations.history;
    // This viewer's part in the shared document: its PDF document, its emits
    // and the drafts open in its editor.
    const documentAnnotationsView: IPdfDocumentAnnotationsView = {
        document: documentSession,
        originalPath: options.originalPath,
        emitAnnotationState: (state) => options.emitAnnotationState(state),
        emitAnnotationModified: () => options.emitAnnotationModified(),
        commitPendingDraftsForSave: () => annotationEditorSurface.commitPendingTextBoxDraftsForSave(),
        getPendingTextCompletion: () => annotationEditorSurface.getPendingTextCompletion(),
        isEditing: (annotationId) => annotationEditorSurface.editingId.value === annotationId,
        getTextBoxDraftRect: (annotationId) =>
            annotationEditorSurface.hasTextBoxDraftPending(asAnnotationId(annotationId))
                ? annotationEditorSurface.getTextBoxDraftRect(asAnnotationId(annotationId))
                : null,
    };
    const detachAnnotationsView = documentAnnotations.attachView(documentAnnotationsView);
    onScopeDispose(detachAnnotationsView);
    documentSession.registerDisposable(detachAnnotationsView);
    const emitForcedAnnotationMutation = () => options.emitAnnotationModified({ forceDirty: true });

    const annotationApplication = documentAnnotations.application;
    // A Blob-backed view can still show the original bytes after a save.
    // Keep deleted refs hidden after the store retires them, until the view
    // loads the new revision.
    const retiredPdfAnnotationIds = shallowRef(new Set<string>());
    const hiddenPdfAnnotationIds = computed(
        () =>
            new Set([
                ...retiredPdfAnnotationIds.value,
                ...[...documentAnnotations.entitiesByPage.value.values()]
                    .flat()
                    .filter((entity) => !isReadOnlyAnnotation(entity))
                    .flatMap((entity) => normalizePdfAnnotationId(entity.identity.pdfRef) ?? []),
            ]),
    );
    const resolveStampImage = createPdfAnnotationStampImageResolver(documentSession);
    const { textBoxDrafts, textBoxDraftGenerations } = documentAnnotations;
    watch(
        documentAnnotations.entities,
        (snapshotIncludingDeleted) => {
            const nextRetiredPdfAnnotationIds = new Set(retiredPdfAnnotationIds.value);
            snapshotIncludingDeleted.forEach((entity) => {
                const pdfAnnotationId = normalizePdfAnnotationId(entity.identity.pdfRef);
                if (pdfAnnotationId && entity.deleted && !isReadOnlyAnnotation(entity)) {
                    nextRetiredPdfAnnotationIds.add(pdfAnnotationId);
                }
            });
            if (!sameStringSet(retiredPdfAnnotationIds.value, nextRetiredPdfAnnotationIds)) {
                retiredPdfAnnotationIds.value = nextRetiredPdfAnnotationIds;
            }
        },
        {
            immediate: true,
            flush: 'sync',
        },
    );
    const annotationDocumentIdentity = documentAnnotations.documentIdentity;
    // Canonical records describe the loaded bytes. Save and
    // file-history undo can rewrite the working copy in place and reload the
    // same path, so path-keyed identity cannot identify the loaded document or
    // preserve commands that invert edits. Reload clears the proxy before
    // publishing the next one, so the swap only affects the loaded document;
    // the document owner decides whether the swap starts a fresh store.
    let lastLoadedPdfDocument = documentSession.pdfDocument.value;
    watch(documentSession.pdfDocument, (document) => {
        if (!document || document === lastLoadedPdfDocument) {
            return;
        }
        const replacesLoadedDocument = lastLoadedPdfDocument !== null;
        lastLoadedPdfDocument = document;
        if (retiredPdfAnnotationIds.value.size > 0) {
            retiredPdfAnnotationIds.value = new Set();
        }
        if (replacesLoadedDocument) {
            documentAnnotations.replaceLoadedDocument(documentSession.captureFence().documentRevision, options.isAnySaving.value);
        }
    });
    const selectionMarkupStyle = (subtype: Parameters<typeof textMarkupStyle>[1]) =>
        textMarkupStyle(options.annotationSettings.value, subtype);
    function emitAnnotationOpenNoteWithReconciliation(comment: IAnnotationCommentSummary) {
        emitCanonicalAnnotationOpenNote({
            annotationApplication,
            annotationComments: documentAnnotations.comments,
            comment,
            emitAnnotationOpenNote: options.emitAnnotationOpenNote,
        });
    }
    const pagePointResolver = createPdfPagePointResolver({
        viewerContainer: options.viewerContainer,
        currentPage: viewport.currentPage,
    });
    const textSelectionCache = useAnnotationTextSelectionCache({
        viewerContainer: options.viewerContainer,
        currentPage: viewport.currentPage,
        allowCrossPage: true,
    });
    const paintsPage = (pageIndex: number) => documentAnnotations.paintsPage(documentSession, pageIndex);
    const annotationEditorSurface = usePdfAnnotationEditorSurface({
        annotationApplication,
        entitiesByPage: documentAnnotations.entitiesByPage,
        paintsPage,
        isActive: options.isActive,
        activeTool: options.annotationTool,
        authorName: options.authorName,
        ...(options.penTabletMode ? { penTabletMode: options.penTabletMode } : {}),
        ...(options.penPressure ? { penPressure: options.penPressure } : {}),
        onCreationCompleted: options.emitAnnotationToolAutoReset,
        onTextBoxDraftChanged: documentAnnotations.setTextBoxDraft,
        getTextBoxDraftText: (annotationId) => textBoxDrafts.get(annotationId) ?? null,
        isOriginalAppearance: (entity) =>
            isReadOnlyAnnotation(entity) ||
            rendering.isOriginalAppearance(
                requirePageNumber(entity.pageIndex + 1),
                originalAnnotationPaintRef(documentSession.pdfDocument.value, entity),
            ),
        isNativeTextBoxAppearance: (entity) =>
            rendering.isNativeTextBoxAppearance(requirePageNumber(entity.pageIndex + 1), entity.identity.id),
        fitTextBox: async (_entity, proposal) => {
            const identity = annotationDocumentIdentity.value;
            const revision = options.documentRevisionToken.value;
            await ensureAnnotationProjectionReady();
            const document = documentSession.pdfDocument.value;
            if (!document) {
                throw new DOMException('Text appearance document closed', 'AbortError');
            }
            return fitNativeTextBox(
                proposal,
                await document.getPage(proposal.pageIndex + 1),
                documentAnnotations.getWriterParseResult(),
                readPdfDocumentOriginalAnnotations(document),
                options.workingCopyPath.value,
            )
                .then((fitted) => {
                    if (annotationDocumentIdentity.value !== identity || options.documentRevisionToken.value !== revision) {
                        throw new DOMException('Text appearance source changed', 'AbortError');
                    }
                    return fitted;
                })
                .catch((error: unknown) => {
                    rendering.presentPageRenderFailure(requirePageNumber(proposal.pageIndex + 1), error);
                    throw error;
                });
        },
        publishTextBoxAppearance: async (proposal, handoff, isInputCurrent, appearance) => {
            const documentIdentity = annotationDocumentIdentity.value;
            const document = documentSession.pdfDocument.value;
            if (!document) {
                throw new DOMException('Text appearance document closed', 'AbortError');
            }
            const pageNumber = requirePageNumber(proposal.pageIndex + 1);
            const isCurrent = () => annotationDocumentIdentity.value === documentIdentity && isInputCurrent();
            const accept = () => {
                if (!isCurrent()) {
                    throw new DOMException('Text appearance input changed', 'AbortError');
                }
                handoff();
            };
            const published = await rendering
                .publishAnnotationPaint(pageNumber, {
                    signature: pagePaint(proposal.pageIndex, proposal).signature,
                    async prepare(page, captureSettlement, signal, reserveAppearanceBytes) {
                        const input = await rendering.prepareCanvasAnnotations(page, captureSettlement, signal, reserveAppearanceBytes, {
                            entity: proposal,
                            appearance,
                        });
                        if (!input) {
                            throw new DOMException('Text appearance document closed', 'AbortError');
                        }
                        return input;
                    },
                    isCurrent,
                    commit: accept,
                })
                .catch((error: unknown) => {
                    if (!isAbortError(error) || (options.isActive.value && documentSession.pdfDocument.value === document)) {
                        throw error;
                    }
                    return false;
                });
            if (!published) {
                accept();
            }
        },
        textBoxDraftRects: documentAnnotations.textBoxDraftRects,
        getTextBoxDraftGeneration: (annotationId) => textBoxDraftGenerations.get(annotationId),
        beforeTextBoxEdit: (annotationId) => documentAnnotations.commitDraftIfOpen(annotationId, documentAnnotationsView),
        getPendingTextCompletion: documentAnnotations.getPendingTextCompletion,
        onToolCancel: options.emitAnnotationToolCancel,
        settings: options.annotationSettings,
        resolveStampImage,
        emitAnnotationModified: options.emitAnnotationModified,
        runHistoryTransaction: (action) => appAnnotationHistory.runTransaction(() => annotationApplication.value.store.batch(action)),
        undo: () => appAnnotationHistory.undoForEditor(),
        redo: () => appAnnotationHistory.redoForEditor(),
        emitShapeContextMenu: options.emitShapeContextMenu,
        getPageGeometry: (pageIndex) => {
            const metric = documentSession.pageMetrics.value[pageIndex];
            if (!metric) {
                return null;
            }
            const userUnit = metric.userUnit && metric.userUnit > 0 ? metric.userUnit : 1;
            return {
                viewRotation: options.viewRotation?.value ?? 0,
                pageView: [
                    0,
                    0,
                    (metric.rotation === 90 || metric.rotation === 270 ? metric.height : metric.width) / userUnit,
                    (metric.rotation === 90 || metric.rotation === 270 ? metric.width : metric.height) / userUnit,
                ],
                rotation: ([0, 90, 180, 270] as const).includes(metric.rotation as 0 | 90 | 180 | 270)
                    ? (metric.rotation as 0 | 90 | 180 | 270)
                    : 0,
            };
        },
        emitOpenNote: (entity) => {
            const comment =
                documentAnnotations.comments.value.find((candidate) => candidate.appAnnotationId === entity.identity.id) ??
                findCanonicalAnnotationComment(annotationApplication.value, entity.identity.id);
            if (isNoteEligibleComment(comment)) {
                emitAnnotationOpenNoteWithReconciliation(comment);
            }
        },
    });
    watch(
        options.isActive,
        (isActive) => {
            if (!isActive) {
                void annotationEditorSurface
                    .suspendInteraction()
                    ?.catch((error) => BrowserLogger.debug('annotations', 'Hidden text draft retained after protection failed', error));
            }
        },
        { flush: 'sync' },
    );
    provide(annotationEditorSurfaceKey, annotationEditorSurface);
    const shapeTool = usePdfShapeTool({
        annotationApplication,
        entitiesByPage: annotationEditorSurface.entitiesByPage,
        markModified: options.emitAnnotationModified,
    });
    const createSelectionMarkup = createPdfAnnotationSelectionMarkup({
        resolveGeometry: (range) =>
            resolvePdfAnnotationSelectionGeometry({
                documentSession,
                getViewRotation: () => options.viewRotation?.value ?? 0,
                viewerContainer: options.viewerContainer.value,
                range,
            }),
        createHighlights: (pages, request: ICreatePdfAnnotationSelectionMarkupRequest) =>
            appAnnotationHistory.runTransaction(() =>
                pages.map((page) => {
                    const previewText = page.previewText;
                    const entity = annotationEditorSurface.createHighlightFromSelection(
                        page.pageNumber - 1,
                        page.quadPoints,
                        {
                            subtype: request.subtype,
                            color: request.style.color,
                            opacity: request.style.opacity,
                            selectedText: page.selectedText,
                        },
                        previewText
                            ? {
                                  resolveSelectedText: (quadPoints) =>
                                      resolvePdfAnnotationPreviewTextFromMarkerRects(
                                          request.subtype,
                                          quadPoints,
                                          previewText.textItems,
                                          previewText.viewport,
                                      ),
                              }
                            : undefined,
                    );
                    return entity.identity.id;
                }),
            ),
        completeCreation: annotationEditorSurface.completeCreation,
        selectCreated: annotationEditorSurface.select,
        emitModified: options.emitAnnotationModified,
        onCreated: (annotationId, withNote) => {
            if (!withNote) {
                return;
            }
            const comment = findCanonicalAnnotationComment(annotationApplication.value, annotationId);
            emitAnnotationOpenNoteWithReconciliation(comment);
        },
        getActiveTool: () => options.annotationTool.value,
    });
    const selectionLifecycle = createAnnotationSelectionLifecycle({
        getActiveTool: () => options.annotationTool.value,
        consumeSelection: textSelectionCache.consumeSelection,
        // The markup belongs to the document the request started on: the last
        // check before the store mutation also holds that document's fence.
        create: (request, isRequestCurrent) => {
            const fence = documentSession.captureFence();
            return createSelectionMarkup(request, () => documentSession.isCurrent(fence) && isRequestCurrent());
        },
    });
    const failCommentAtPoint = createAnnotationCreationFailureReporter(options.reportAnnotationFailure);
    function commentAtPoint(
        pageNumber: TPageNumber,
        pageX: number,
        pageY: number,
        _pointOptions: { preferTextAnchor?: boolean } = {},
    ): TAnnotationCreationOutcome {
        if (!options.viewerContainer.value) {
            return failCommentAtPoint('viewer-not-ready', pageNumber);
        }
        if (!findPdfPageContainer(options.viewerContainer.value, pageNumber)) {
            return failCommentAtPoint('page-not-rendered', pageNumber);
        }
        const position = markerRectFromPoint(pageX, pageY);
        if (!position) {
            return failCommentAtPoint('viewer-not-ready', pageNumber);
        }
        const created = annotationEditorSurface.createNoteAt(pageNumberToPageIndex(pageNumber), position, { open: true });
        annotationEditorSurface.select([created.identity.id]);
        options.emitAnnotationModified();
        const comment = findCanonicalAnnotationComment(annotationApplication.value, created.identity.id);
        emitAnnotationOpenNoteWithReconciliation(comment);
        return {
            status: 'created',
            annotationId: created.identity.id,
        };
    }
    // A command naming its tool marks the selection it finds with that tool's
    // style, whatever tool this viewer was last given.
    async function highlightSelectionInternal(withNote: boolean, explicitTool?: TAnnotationTool) {
        const selection = textSelectionCache.getSelectionSnapshotForCommentAction();
        const tool = explicitTool ?? options.annotationTool.value;
        const subtype = subtypeForAnnotationTool(tool);
        const style = selectionMarkupStyle(subtype);
        await Promise.resolve();
        if (!selection) {
            return {
                status: 'failed',
                reason: 'no-selection',
            } as const;
        }
        return selectionLifecycle.request({
            selection,
            tool,
            subtype,
            style,
            withNote,
            requireActiveTool: !explicitTool && isSelectionMarkupTool(tool),
        });
    }
    async function maybeApplySelectionMarkup(explicitRange: Range | null = null) {
        const tool = options.annotationTool.value;
        if (!isSelectionMarkupTool(tool)) {
            return false;
        }
        const selection = explicitRange
            ? textSelectionCache.getSelectionSnapshotForRange(explicitRange)
            : textSelectionCache.getSelectionSnapshotForToolActivation();
        if (!selection) {
            return false;
        }
        const subtype = subtypeForAnnotationTool(tool);
        const outcome = await selectionLifecycle.activate({
            selection,
            tool,
            subtype,
            style: selectionMarkupStyle(subtype),
            withNote: false,
        });
        return outcome.status === 'created';
    }
    async function createTextMarkupFromText(
        target: ICreateTextMarkupFromTextOptions,
        // The request's document; false once a reload or replacement took over.
        isCurrent: () => boolean = () => true,
    ): Promise<ICreateTextMarkupFromTextResult> {
        const requestedTool = options.annotationTool.value;
        const requestedSubtype: ICreateTextMarkupFromTextResult['subtype'] =
            target.markup === 'underline'
                ? 'Underline'
                : target.markup === 'strikethrough'
                  ? 'StrikeOut'
                  : target.markup === 'squiggly'
                    ? 'Squiggly'
                    : 'Highlight';
        const requestedStyle = selectionMarkupStyle(requestedSubtype);
        await Promise.resolve();
        const requestedPageNumber = Number.isFinite(target.pageNumber)
            ? Math.max(1, Math.trunc(target.pageNumber))
            : viewport.currentPage.value;
        const pageNumber = requirePageNumber(requestedPageNumber);
        const requestedText = target.text.trim();
        const occurrence =
            typeof target.occurrence === 'number' && Number.isFinite(target.occurrence) ? Math.max(1, Math.trunc(target.occurrence)) : 1;
        const subtype = requestedSubtype;
        const result = (
            created: boolean,
            matchedText: string | null,
            reason?: string,
            failureReason?: TAnnotationCreationFailureReason,
        ) => ({
            created,
            pageNumber,
            requestedText,
            matchedText,
            occurrence,
            subtype,
            ...(reason ? { reason } : {}),
            ...(failureReason ? { failureReason } : {}),
        });
        if (!requestedText) {
            return result(false, null, 'Text is required.');
        }
        if (!isCurrent()) {
            return result(false, null, 'The document changed before the annotation was created.');
        }
        if (documentSession.numPages.value > 0 && pageNumber > documentSession.numPages.value) {
            return result(false, null, `Page ${pageNumber} is outside the document.`);
        }
        const pageContainer = findPdfPageContainer(options.viewerContainer.value, pageNumber);
        if (!pageContainer) {
            return result(false, null, `Page ${pageNumber} is not rendered.`);
        }
        const textLayer = pageContainer.querySelector<HTMLElement>('.text-layer');
        if (!textLayer) {
            return result(false, null, `Text was not found on page ${pageNumber}.`);
        }
        const match = buildRangeFromPageText(pageContainer, {
            text: requestedText,
            occurrence,
            caseSensitive: target.caseSensitive !== false,
            ...(target.wholeWord === undefined ? {} : { wholeWord: target.wholeWord }),
        });
        if (!match) {
            return result(false, null, `Text was not found on page ${pageNumber}.`);
        }
        const outcome = await createSelectionMarkup(
            {
                range: match.range,
                tool: requestedTool,
                subtype,
                style: requestedStyle,
                withNote: target.withNote === true,
                requireActiveTool: false,
            },
            isCurrent,
        );
        if (outcome.status === 'cancelled') {
            return result(false, match.matchedText, 'The document changed before the text markup was created.');
        }
        if (outcome.status === 'failed') {
            return result(false, match.matchedText, 'The selected text could not be resolved.', outcome.reason);
        }
        return result(true, match.matchedText);
    }
    function buildAnnotationContextMenuPayload(
        comment: IAnnotationCommentSummary | null,
        clientX: number,
        clientY: number,
    ): IAnnotationContextMenuPayload {
        const selectionRange = textSelectionCache.getSelectionRangeForCommentAction();
        const target = pagePointResolver.resolvePagePointTarget(clientX, clientY);
        return {
            comment,
            clientX,
            clientY,
            hasSelection: Boolean(selectionRange),
            // Read as the browser copies it: a Range drops the text layer's line breaks.
            selectionText: selectionRange ? (textSelectionCache.restoreSelectionRange(selectionRange)?.toString() ?? '') : '',
            pageNumber: target?.pageNumber === undefined ? null : requirePageNumber(target.pageNumber),
            pageX: target?.pageX ?? null,
            pageY: target?.pageY ?? null,
        };
    }
    const highlight = {
        highlightSelection: (tool?: TAnnotationTool) =>
            highlightSelectionInternal(false, tool).then((outcome) => outcome.status === 'created'),
        commentSelection: () => highlightSelectionInternal(true).then((outcome) => outcome.status === 'created'),
        createTextMarkupFromText,
        commentAtPoint,
    };
    const disposeSelectionInteraction = createAnnotationSelectionInteractionController({
        viewerContainer: options.viewerContainer,
        isActive: options.isActive,
        annotationTool: options.annotationTool,
        selectionCache: textSelectionCache,
        selectionLifecycle,
        applySelectionMarkup: maybeApplySelectionMarkup,
    });
    documentSession.registerDisposable(disposeSelectionInteraction);
    function summaryFromTarget(target: EventTarget | null) {
        if (!(target instanceof Element)) {
            return null;
        }
        const id = target.closest<HTMLElement>('[data-annotation-id]')?.dataset.annotationId;
        if (!id) {
            return null;
        }
        return (
            documentAnnotations.comments.value.find((comment) => comment.appAnnotationId === id) ??
            annotationApplication.value.listCommentSummaries().find((comment) => comment.appAnnotationId === id) ??
            null
        );
    }
    function summaryEntity(comment: IAnnotationCommentSummary) {
        const id = annotationApplication.value.annotationIdForSummary(comment);
        return id ? annotationApplication.value.store.get(id) : null;
    }
    function deleteSummaryEntity(comment: IAnnotationCommentSummary, markModified: boolean) {
        const entity = summaryEntity(comment);
        if (!entity) {
            return false;
        }
        if (!entity.deleted) {
            annotationApplication.value.store.delete(entity.identity.id);
        }
        if (markModified) {
            options.emitAnnotationModified();
        }
        return true;
    }
    const crud = {
        focusAnnotationComment: async (comment: IAnnotationCommentSummary) => {
            const id = annotationApplication.value.annotationIdForSummary(comment);
            if (id) {
                annotationEditorSurface.select([id]);
            }
            // The marker anchors a note to the first line. Navigation must
            // reveal the entire marked passage, not center that first line.
            const quads = comment.markupGeometry;
            let navigationRect = comment.markerRect;
            if (quads?.length) {
                const left = Math.min(...quads.map((rect) => rect.left));
                const top = Math.min(...quads.map((rect) => rect.top));
                navigationRect = {
                    left,
                    top,
                    width: Math.max(...quads.map((rect) => rect.left + rect.width)) - left,
                    height: Math.max(...quads.map((rect) => rect.top + rect.height)) - top,
                };
            }
            const navigation = viewport.singlePageScroll.scrollToPage(requirePageNumber(comment.pageNumber), {
                markerRect: navigationRect,
                navigationSource: 'annotation',
            });
            // Whether the passage was reached; a newer command, physical input
            // or the document's end owns the view and its follow-on edit instead.
            return typeof navigation !== 'object' || (await navigation.finished).kind === 'arrived';
        },
        // The sidebar and note windows name an annotation by its summary; each
        // command is one undo step on the store entity the summary resolves to.
        updateAnnotationComment: (comment: IAnnotationCommentSummary, text: string) =>
            appAnnotationHistory.runTransaction(() => {
                const entity = summaryEntity(comment);
                if (!entity) {
                    return false;
                }
                if (entity.kind !== 'shape' && entity.kind !== 'placed-image') {
                    annotationApplication.value.store.setNoteText(entity.identity.id, text);
                }
                return true;
            }),
        moveAnnotationMarker: (comment: IAnnotationCommentSummary, rect: IAnnotationMarkerRect) =>
            appAnnotationHistory.runTransaction(() => {
                const entity = summaryEntity(comment);
                if (!entity) {
                    return false;
                }
                const previous = entity.kind === 'note' ? entity.position : entity.kind === 'text-box' ? entity.rect : null;
                // A note holds the icon its writer saves, so it does not move again on Save.
                const next =
                    entity.kind === 'note' ? textNotePosition(rect, annotationEditorSurface.getPageGeometry(entity.pageIndex)) : rect;
                if (previous && (['left', 'top', 'width', 'height'] as const).some((key) => previous[key] !== next[key])) {
                    if (entity.kind === 'note') {
                        annotationApplication.value.store.updateNote(entity.identity.id, { position: next });
                    } else {
                        annotationApplication.value.store.updateTextBox(entity.identity.id, { rect });
                    }
                }
                emitForcedAnnotationMutation();
                return true;
            }),
        deleteAnnotationComment: (comment: IAnnotationCommentSummary) =>
            Promise.resolve(!comment.readOnly && appAnnotationHistory.runTransaction(() => deleteSummaryEntity(comment, true))),
        deleteReopenedEditorAnnotation: (comment: IAnnotationCommentSummary) =>
            Promise.resolve(appAnnotationHistory.runTransaction(() => deleteSummaryEntity(comment, true))),
        /** Tombstones the entity without a history step; the host repaints the page. */
        deleteEmbeddedAnnotationDeferred: (comment: IAnnotationCommentSummary) => deleteSummaryEntity(comment, false),
        updateTextMarkupAnnotationColor: (comment: IAnnotationCommentSummary, color: string) =>
            appAnnotationHistory.runTransaction(() => {
                const updated = updateAnnotationColor(annotationApplication.value, comment, color);
                if (updated) {
                    emitForcedAnnotationMutation();
                }
                return updated;
            }),
        handleAnnotationCommentClick: (event: MouseEvent) => {
            const comment = summaryFromTarget(event.target);
            if (!comment) {
                return;
            }
            event.preventDefault();
            event.stopPropagation();
            options.emitAnnotationCommentClick(comment);
        },
        handleAnnotationEditorDblClick: (event: MouseEvent) => {
            const comment = summaryFromTarget(event.target);
            if (!comment) {
                return;
            }
            event.preventDefault();
            event.stopPropagation();
            // The sidebar and the context menu offer a note on the same
            // rule. A markup whose note was cleared still takes a new one.
            if (isNoteEligibleComment(comment)) {
                emitAnnotationOpenNoteWithReconciliation(comment);
            } else {
                options.emitAnnotationCommentClick(comment);
            }
        },
        handleAnnotationCommentContextMenu: (event: MouseEvent) => {
            if (isTouchContextMenuEvent(event)) {
                return;
            }
            const comment = summaryFromTarget(event.target);
            event.preventDefault();
            event.stopPropagation();
            options.emitAnnotationContextMenu(buildAnnotationContextMenuPayload(comment, event.clientX, event.clientY));
        },
    };
    const annotations = {
        highlight,
        crud,
    };
    const getDeletedCanonicalAnnotationIds = () =>
        Array.from(new Set([...retiredPdfAnnotationIds.value, ...documentAnnotations.deletedAnnotationIds.value]));
    const thumbnailHiddenAnnotationIds = computed(() => new Set(getDeletedCanonicalAnnotationIds()));
    const annotationProjectionReady = ref(
        !(options.workingCopyPath.value && options.documentRevisionToken.value && documentSession.pdfDocument.value),
    );
    const editingDraft = computed(
        () =>
            annotationEditorSurface.editingId.value !== null &&
            annotationEditorSurface.hasTextBoxDraftPending(annotationEditorSurface.editingId.value),
    );
    // One page's paint inputs. An accepted text box paints as it will be once its editor hands off.
    function pagePaint(pageIndex: number, accepted?: ITextBoxEntity) {
        const editingId = accepted ? null : annotationEditorSurface.editingId.value;
        const draft = !accepted && editingDraft.value;
        const entities = annotationEditorSurface
            .getEntitiesForPage(pageIndex)
            .map((entity) => (entity.identity.id === accepted?.identity.id ? accepted : annotationEditorSurface.getPaintInput(entity)));
        return {
            entities,
            editingId,
            editingDraft: draft,
            signature: nativeAnnotationPaintIdentity(entities, editingId, options.documentRevisionToken.value, draft),
        };
    }
    // Computed for the pages a view paints and only when it paints them: a document with thousands
    // of annotated pages would otherwise serialize every page whenever one annotation changes.
    const paintIdentities = new Map<number, ComputedRef<string>>();
    function paintIdentity(pageNumber: number) {
        const identity = paintIdentities.get(pageNumber) ?? computed(() => pagePaint(pageNumber - 1).signature);
        paintIdentities.set(pageNumber, identity);
        return identity.value;
    }
    async function preparePagePaint(
        page: IPdfPage,
        annotations: readonly IPdfAnnotation[],
        signal?: AbortSignal,
        reserveAppearanceBytes?: (bytes: number) => void,
        accepted?: IAcceptedNativeTextBox,
    ) {
        const document = documentSession.pdfDocument.value;
        if (!document) {
            return;
        }
        // A saved path can start painting before its ready transition. Only
        // the parse bound to this reader can identify its original appearances.
        const pageIndex = page.pageNumber - 1;
        if (
            !readPdfDocumentOriginalAnnotations(document) &&
            annotationEditorSurface.getEntitiesForPage(pageIndex).some((entity) => entity.kind === 'text-box')
        ) {
            await ensureAnnotationProjectionReady();
            signal?.throwIfAborted();
            if (document !== documentSession.pdfDocument.value) {
                throw new DOMException('Text appearance document changed', 'AbortError');
            }
        }
        return prepareNativeTextBoxPagePaint({
            document,
            page,
            annotations,
            ...pagePaint(pageIndex, accepted?.entity),
            acceptedAppearance: accepted?.appearance,
            excludedIds: hiddenPdfAnnotationIds.value,
            writerParse: documentAnnotations.getWriterParseResult(),
            workingCopyPath: options.workingCopyPath.value,
            currentInput: rendering.getCommittedAnnotationInput(requirePageNumber(page.pageNumber)),
            signal,
            reserveAppearanceBytes,
        });
    }
    const detachProjection = rendering.attachAnnotationProjection({
        hiddenAnnotationIds: hiddenPdfAnnotationIds,
        annotationProjectionReady,
        canvasHiddenAnnotationIds: hiddenPdfAnnotationIds,
        thumbnailHiddenAnnotationIds,
        paintIdentity,
        preparePagePaint,
    });
    async function ensureAnnotationProjectionReady(isCurrent?: () => boolean) {
        const fence = documentSession.captureFence();
        await documentAnnotations.feedStoreFromWriterParse(documentSession, options.originalPath);
        if (isCurrent ? isCurrent() : documentSession.isCurrent(fence)) {
            annotationProjectionReady.value = true;
        }
    }
    const unsubscribeDocumentTransitions = documentSession.subscribe((transition) => {
        if (!transition.isCurrent()) {
            return;
        }
        if (transition.phase === 'invalidated') {
            annotationProjectionReady.value = true;
            textSelectionCache.clearSelectionCache();
            paintIdentities.clear();
            return;
        }
        // Each load and revision this view presents is read once into the
        // document's store. A rotation changes the native parser's projected
        // geometry, so it is read too, but the new page raster is not held
        // behind a document-wide annotation index pass.
        if (transition.phase === 'ready') {
            if (transition.plan.rotationDelta === undefined) {
                annotationProjectionReady.value = false;
            }
            void ensureAnnotationProjectionReady(() => transition.isCurrent());
        }
    });
    watch(
        () => [options.src.value, options.workingCopyPath.value] as const,
        ([next], [previous]) => {
            if (next !== previous) {
                options.clearPendingImagePlacement();
            }
        },
    );
    documentSession.registerDisposable(() => textSelectionCache.clearSelectionCache());
    documentSession.registerDisposable(detachProjection);
    documentSession.registerDisposable(unsubscribeDocumentTransitions);
    const saveTransaction = usePdfViewerSaveTransaction({
        pdfDocument: documentSession.pdfDocument,
        annotationApplication,
        documentRevisionToken: options.documentRevisionToken,
        commitPendingEditorDraftsForSave: documentAnnotations.commitPendingDraftsForSave,
        getAllShapes: shapeTool.getAllShapes,
        getDeletedEmbeddedShapeAnnotationIds: shapeTool.getDeletedEmbeddedAnnotationIds,
        getDeletedEmbeddedShapeStableKeys: shapeTool.getDeletedEmbeddedShapeStableKeys,
    });
    return {
        annotations,
        annotationApplication,
        captureCanonicalAnnotationRecovery: (additionalDrafts: TAnnotationRecoveryDraftInput = []): ICanonicalAnnotationRecovery => {
            const drafts = Array.from(textBoxDrafts, ([annotationId, text]) => {
                const entity = annotationApplication.value.store.get(asAnnotationId(annotationId));
                if (entity?.kind !== 'text-box') {
                    return null;
                }
                // The draft's rectangle comes from the viewer whose editor holds it.
                const geometry = documentAnnotations.getTextBoxDraftRect(entity.identity.id);
                return {
                    annotationId: entity.identity.id,
                    kind: 'text-box' as const,
                    canonicalRevision: entity.revision,
                    text,
                    ...(geometry ? { geometry } : {}),
                    generation: textBoxDraftGenerations.get(annotationId) ?? 0,
                };
            }).filter((draft) => draft !== null);
            return captureCanonicalAnnotationRecovery(annotationApplication.value.store, (entities) => [
                ...drafts,
                ...(typeof additionalDrafts === 'function' ? additionalDrafts(entities) : additionalDrafts),
            ]);
        },
        restoreCanonicalAnnotationRecovery: (value: unknown) => {
            const recovery = restoreCanonicalAnnotationRecovery(annotationApplication.value.store, value);
            const textBoxDraftRecovery = recovery.drafts.filter((draft) => draft.kind === 'text-box');
            documentAnnotations.restoreTextBoxDrafts(textBoxDraftRecovery);
            textBoxDraftRecovery.forEach((draft) => {
                annotationEditorSurface.restoreTextBoxDraftPending(draft.annotationId, draft.geometry);
            });
            return recovery;
        },
        // The store is not reactive: its snapshot is the framework dependency.
        hasCanonicalAnnotationChanges: () => {
            void documentAnnotations.entities.value;
            return annotationApplication.value.store.hasChangesSinceSavedBaseline() || textBoxDrafts.size > 0;
        },
        hasCanonicalShapeChanges: () => {
            void documentAnnotations.entities.value;
            return annotationApplication.value.store.hasChangesSinceSavedBaseline('shape');
        },
        getDeletedCanonicalAnnotationIds,
        getDeletedPersistedCanonicalAnnotationCount: () => annotationApplication.value.store.countDirtyPersistedDeletions(),
        shapeTool,
        annotationSettings: options.annotationSettings,
        highlightComposable: highlight,
        commentCrud: crud,
        annotationEditorSurface,
        paintsPage,
        registerShapeHistoryCommand: appAnnotationHistory.registerCommand,
        appAnnotationHistory,
        canvasHiddenAnnotationIds: hiddenPdfAnnotationIds,
        ...saveTransaction,
        finalizeImagePlacement: async (payload: IPdfPlacedImageFinalizePayload) => {
            const application = annotationApplication.value;
            const fence = documentSession.captureFence();
            const documentIdentity = annotationDocumentIdentity.value;
            if (options.isAnySaving.value || payload.signal?.aborted) {
                return false;
            }
            const pageNumber = requirePageNumber(payload.pageNumber, documentSession.numPages.value);
            const pageIndex = pageNumberToPageIndex(pageNumber);
            const viewRotation = payload.viewRotation;
            const metric = documentSession.pageMetrics.value[pageIndex];
            if (!metric) {
                return false;
            }
            const id = payload.appAnnotationId ? asAnnotationId(payload.appAnnotationId) : null;
            const previous = id ? application.store.get(id) : null;
            if (id && (!previous || previous.deleted || previous.kind !== 'placed-image' || previous.pageIndex !== pageIndex)) {
                return false;
            }
            try {
                const image = await preparePdfAnnotationRaster(payload);
                await annotationEditorSurface.commitPendingTextBoxDraftsForSave();
                if (
                    payload.signal?.aborted ||
                    options.isAnySaving.value ||
                    annotationApplication.value !== application ||
                    annotationDocumentIdentity.value !== documentIdentity ||
                    !documentSession.isCurrent(fence) ||
                    (id && application.store.get(id)?.revision !== previous?.revision)
                ) {
                    return false;
                }
                const rect = unrotateAnnotationPlacementRect(
                    {
                        left: payload.x,
                        top: payload.y,
                        width: payload.width,
                        height: payload.height,
                    },
                    viewRotation,
                    metric,
                );
                const rotation = (((payload.rotationDegrees - viewRotation) % 360) + 360) % 360;
                const created = id
                    ? application.store.updatePlacedImage(id, {
                          rect,
                          rotation,
                          image,
                      })
                    : annotationEditorSurface.createStampAt(pageIndex, rect, image, { rotation });
                annotationEditorSurface.select([created.identity.id]);
                options.emitAnnotationToolAutoReset();
                return true;
            } catch (error) {
                if (!payload.signal?.aborted) {
                    BrowserLogger.warn('annotations', 'Failed to create image annotation', error);
                }
                return false;
            }
        },
    };
};

export type TPdfAnnotationSession = ReturnType<typeof createPdfAnnotationSession>;
