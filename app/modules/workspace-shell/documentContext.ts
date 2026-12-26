import { useTextReview } from '@app/modules/workspace-shell/composables/useTextReview';
import type { TPageSelection } from '@pdf-core/pdfPageSelection';
import type { InjectionKey } from 'vue';
import { createWorkspaceDocumentRecovery } from '@app/modules/workspace-shell/checkpoint/createWorkspaceDocumentRecovery';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';
import { getFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { createPdfSourceDataReader, createPdfDocumentSessionSlot } from '@app/modules/pdf-viewer/public/documentSession';
import { useOcrTextContent, usePdfHistory } from '@app/modules/pdf-viewer/public/viewerState';
import { createPdfDocumentAnnotations } from '@app/modules/pdf-viewer/public/annotations';
import { useWorkspaceSaveService } from '@app/modules/workspace-shell/composables/file-operations/useWorkspaceSaveService';
import { hasViewerShapeChanges } from '@app/modules/workspace-shell/annotations/hasViewerShapeChanges';
import { useUnencryptedSaveNotice } from '@app/modules/workspace-shell/composables/useUnencryptedSaveNotice';
import { useShutdownSaveFlushReporting } from '@app/modules/workspace-shell/composables/useShutdownSaveFlushReporting';
import { useWorkspaceDocumentLifecycleEffects } from '@app/modules/workspace-shell/composables/useWorkspaceDocumentLifecycleEffects';
import { useDocumentWorkspaceOptimizeDialog } from '@app/modules/workspace-shell/composables/useDocumentWorkspaceOptimizeDialog';
import { useWorkspaceExport } from '@app/modules/workspace-shell/composables/useWorkspaceExport';
import { useWorkspaceFailureSurface } from '@app/modules/workspace-shell/composables/useWorkspaceFailureSurface';
import { useWorkspaceFileLifecycleController } from '@app/modules/workspace-shell/composables/useWorkspaceFileLifecycleController';
import { useWorkspaceAnnotationSession } from '@app/modules/workspace-shell/composables/useWorkspaceAnnotationSession';
import { prepareDocumentViewsForHistorySwap } from '@app/modules/workspace-shell/document-sessions/prepareDocumentViewsForRevisionSwap';
import { usePageOpsHandlers } from '@app/modules/workspace-shell/composables/usePageOpsHandlers';
import { useWorkspaceSplitPayload } from '@app/modules/workspace-shell/composables/useWorkspaceSplitPayload';
import { getDocumentFilesCapability, getDocumentPdfCapability, getDocumentPdfSharer } from '@app/utils/platformDocuments';
import { useDocxExport } from '@app/composables/useDocxExport';
import { useWorkspacePrint } from '@app/modules/workspace-shell/composables/useWorkspacePrint';
import { useWorkspacePdfShare } from '@app/modules/workspace-shell/composables/useWorkspacePdfShare';
import { useMetadataSession } from '@app/modules/workspace-shell/composables/useMetadataSession';
import type { IWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { createPrintableSourceDataResolver } from '@app/modules/workspace-shell/composables/createPrintableSourceDataResolver';
import {
    useWorkspaceDocumentDriver,
    type IWorkspaceDriverPrintRequest,
} from '@app/modules/workspace-shell/viewers/workspaceDocumentDriver';
import type { IDocumentSourceCapabilities } from '@app/modules/document-viewer/public/pageSource';
import { EMPTY_SOURCE_CAPABILITIES } from '@app/modules/workspace-shell/document-sessions/useDocumentSourceSession';
import {
    discardScanCleanupDocumentState,
    flushScanCleanupDocumentPreferencesStore,
    flushScanCleanupPreferencesStore,
} from '@app/modules/scan-cleanup/public/runtime';
import { useScanCleanupSourceSha256 } from '@app/modules/scan-cleanup/public/sourceIdentity';
import { captureFailureForPresentation } from '@app/utils/failureReporter';
import { useFailureToast } from '@app/composables/useFailureToast';
import { createDocumentViews } from '@app/modules/workspace-shell/document-sessions/createDocumentViews';
import type { TDocumentEditState } from '@app/modules/workspace-shell/document-sessions/createWorkspaceDocumentView';
import { createReadingViewLifecycleHooks } from '@app/modules/workspace-shell/document-sessions/recentReadingView';
import { createDocumentJobReleaser } from '@app/modules/workspace-shell/document-sessions/documentJobRelease';
import { beginOpenSurfaceWithPageShape } from '@app/modules/workspace-shell/composables/document-session/resolvePdfOpeningGeometry';
import type { TDocumentOperationKind } from '@app/types/documentOperationKind';
import { isNotNil } from 'es-toolkit/predicate';
import {
    describeDjvuConversionActivity,
    describeDocxExportActivity,
    describeOcrActivity,
    describeOptimizeActivity,
    describePrintPreparationActivity,
    describeSaveWaitActivity,
    describeSharePdfActivity,
    describeRasterExportActivity,
    describeScanCleanupActivity,
    usePageOperationActivity,
    type IDocumentActivity,
} from '@app/modules/workspace-shell/documentActivity';

/**
 * Jobs that hold the document's lease for their whole run, so a commit queued behind them would wait out the job.
 * A raster export holds it only while it pins the revision it renders.
 */
const LONG_LEASE_KINDS: ReadonlySet<TDocumentOperationKind> = new Set<TDocumentOperationKind>(['docx-export', 'share-pdf']);

/**
 * One document's context: the controller, the working copy and its
 * lifecycle, metadata, annotations, save, history, page operations, print and
 * export. DocumentSessionHost creates it once per document, outside any tab's
 * mount, so it outlives the views that show it. Each mounted view attaches a
 * port; no view is the document's. A command that needs a page or a
 * selection takes it from the view that starts it, and every view keeps its
 * own place through what the document does.
 */
export const createDocumentContext = ({ controller }: { controller: IWorkspaceDocumentController }) => {
    const { t } = useTypedI18n();
    const openingTransaction = computed(() => {
        const transaction = controller.snapshot.value.activeTransaction;
        return transaction && transaction.kind !== 'close' ? transaction : null;
    });
    const isMoving = computed(() => controller.operationLease.activeKind.value === 'tab-transfer');
    const isOpeningDocument = computed(() => openingTransaction.value !== null);
    const pendingDocumentPath = computed(() => openingTransaction.value?.target?.originalPath ?? null);
    const pendingDjvuDocumentOpen = computed(() => openingTransaction.value?.target?.isDjvu === true);
    const views = createDocumentViews(controller);
    const activeView = computed(() => [...views.viewPorts.value.values()].find((port) => port.isActive.value));
    const pdfViewerRef = views.pdfViewer;
    const pdfDocument = views.presentedPdfDocument;
    const totalPages = views.reportedPageCount;
    // A document source change resets every view's search.
    const resetSearchCaches = () => views.forEachView((port) => port.search.resetSearchCache());
    // Save and annotation failures reach the user through this surface; an
    // open's failure is told by the tab's document session.
    const failure = useWorkspaceFailureSurface();
    const file = useWorkspaceFileLifecycleController({
        documentAnnotations: () => pdfDocumentAnnotations,
        mapPageIdentity: views.mapPageIdentity,
        prepareHistoryRevisionSwap: (revision, delta) => prepareDocumentViewsForHistorySwap(views, totalPages.value, revision, delta),
        createViewerLifecycleHooks: () => [createReadingViewLifecycleHooks(controller)],
        // The opens the document starts itself (a converted DjVu, a moved
        // tab's restore) are of documents with one view at most.
        getOpenSurface: () => views.soleView.value?.openSurface ?? null,
        runDocumentOpen: (request, run) => views.runDocumentOpen(views.soleView.value, request, run),
        document: controller,
        // A non-preserved saved revision reopens each view where its reader is,
        // before its job is admitted; a preserved same-path save swaps each
        // ready view's revision in place inside the PDF session.
        admitPdfSource: (intent) => {
            if (intent === 'adopt' && !isOpeningDocument.value) {
                views.forEachView((port) => {
                    const identity = port.openSurface.snapshot.value.identity;
                    if (identity) {
                        beginOpenSurfaceWithPageShape(
                            port.openSurface,
                            {
                                documentId: identity.documentId,
                                documentRevision: String(file.documentRevisionToken.value ?? identity.documentRevision),
                                provisional: true,
                            },
                            controller.getView(port.tabId)?.captureReadingAnchor() ?? port.view.currentPage.value,
                            null,
                        );
                    }
                });
            }
            return pdfDocumentSessionSlot.admit(intent);
        },
        resetDocumentPresentation: () => resetDocumentPresentation(),
    });
    // Commits on this document wait while a job owns its bytes: OCR from recognition through applying its result, a
    // DjVu conversion, and a DOCX export, which holds the lease for its whole run. Reading stays live. The lock is a
    // flag each owner's state sets, never a lease turn: OCR apply takes its own turn. It is checked where Save, Undo,
    // Redo and page operations are admitted, never inside a lease turn, so a job's own saves are not refused by it.
    // OCR's run is created further down; nothing reads the lock before then.
    const isMutationLocked = computed(() => {
        const leaseKind = controller.operationLease.activeKind.value;
        return ocr.isActive.value || file.conversionState.value.isConverting || (leaseKind !== null && LONG_LEASE_KINDS.has(leaseKind));
    });
    // Scan Cleanup's source hash, acquired while any mounted view is in Scan Cleanup and kept until the revision changes.
    const scanCleanupSource = useScanCleanupSourceSha256({
        enabled: computed(() =>
            [...views.viewPorts.value.values()].some(
                (port) => controller.getView(port.tabId)?.viewState.value.surfaceMode === 'scan-cleanup',
            ),
        ),
        sourcePath: file.workingCopyPath,
        documentRevision: file.documentRevisionToken,
        // The controller keeps it with the file it was read from, through an evicted tab's remount.
        sha256: computed({
            get: () => controller.file.value.sourceSha256,
            set: (sourceSha256) => controller.commitFile({ sourceSha256 }),
        }),
    });
    const { presentFailureToast } = useFailureToast();
    const { settings: appSettings, save: saveSettings, updateSetting } = useSettings();
    const sourceCapabilitiesReceipt = shallowRef<{
        sourceKey: string;
        capabilities: IDocumentSourceCapabilities;
    } | null>(null);
    const isSaving = ref(false);
    const isSavingAs = ref(false);
    const isAnySaving = computed(() => isSaving.value || isSavingAs.value);
    const isWaitingForOriginalCheck = ref(false);
    const stopBaselineCheckWait = getDocumentFilesCapability().onDocumentBaselineCheckWaitChanged?.((event) => {
        if (event.documentRef === file.workingCopyPath.value) {
            isWaitingForOriginalCheck.value = event.waiting;
        }
    });
    watch(file.workingCopyPath, () => {
        isWaitingForOriginalCheck.value = false;
    });
    if (stopBaselineCheckWait) {
        onScopeDispose(stopBaselineCheckWait);
    }
    const runExclusive = controller.operationLease.runExclusive;
    // A byte mutation clears the drafts, so it starts once they hold the unsaved state, recovered drafts included.
    const runAfterDrafts: typeof runExclusive = (kind, operation) =>
        runExclusive(kind, async (ownership) => {
            await recovery.commitDrafts();
            return operation(ownership);
        });
    const pdfDocumentSessionSlot = createPdfDocumentSessionSlot({
        isAnySaving,
        documentRevisionToken: file.documentRevisionToken,
        workingCopyPath: file.workingCopyPath,
        admitOpeningSource: file.admitOpeningSource,
        src: file.pdfSrc,
        reloadSrc: file.pdfReloadSrc,
        documentLifecycleKey: computed(() => file.originalPath.value ?? pendingDocumentPath.value),
    });

    // Work that could not be stored as drafts is told to the user.
    const reportRecoveryFailure = (cause: unknown) => {
        const message = getErrorMessage(cause);
        const presentation = {
            failure:
                getFailureReceipt(cause) ??
                BrowserLogger.error('annotations', 'Failed to store unsaved work', cause, { code: 'RENDERER_WORKSPACE_OPERATION_FAILED' }),
            title: t('errors.workspace.recoveryProtectionTitle'),
            description: t('errors.workspace.recoveryProtectionDescription', {
                fileName: file.fileName.value ?? controller.snapshot.value.identity.workingCopyPath ?? '',
                message,
            }),
            technicalDetails: message,
        };
        failure.reportFailure(presentation);
    };
    const metadata = useMetadataSession({
        pdfDocument,
        totalPages,
        workingCopyPath: file.workingCopyPath,
        documentRevisionToken: file.documentRevisionToken,
        markDirty: file.markDirty,
        setWorkspaceCommandSink: file.setWorkspaceCommandSink,
        preservesSavedSource: () => pdfDocumentSessionSlot.running()?.intent === 'adopt-preserved',
    });
    const pdfDocumentAnnotations = createPdfDocumentAnnotations({
        workingCopyPath: file.workingCopyPath,
        source: file.pdfSrc,
        documentRevisionToken: file.documentRevisionToken,
        documentSession: computed(() => controller.snapshot.value.identity.documentSessionKey),
        isSaving: isAnySaving,
    });
    const { clearCache: clearOcrCache } = useOcrTextContent();

    const annotations = useWorkspaceAnnotationSession({
        views,
        pdfDocument,
        documentAnnotations: pdfDocumentAnnotations,
        reportNoteFailure: failure.reportNoteFailure,
    });
    const recovery = createWorkspaceDocumentRecovery({
        controller,
        pdfViewer: () => pdfViewerRef.value,
        pdfDocumentAnnotations,
        annotations,
        metadata,
        reportFailure: reportRecoveryFailure,
    });
    const hasPendingUnsavedChanges = computed(
        () =>
            pdfViewerRef.value?.hasCanonicalAnnotationChanges?.() === true ||
            annotations.annotationNoteWindows.value.some((note) => note.dirty) ||
            file.isDirty.value ||
            // Set with the working copy, before history reports a restored document dirty.
            file.recoveryDirtyBaseline.value ||
            metadata.pageLabelState.pageLabelsDirty.value ||
            metadata.bookmarkState.bookmarksDirty.value ||
            metadata.openingPageState.openingPageDirty.value,
    );

    // Close and window close end the document's jobs so no reader holds their decision (#1598),
    // while Save republishes a released revision inside its own document operation lease turn.
    const jobReleaser = createDocumentJobReleaser({
        workingCopyPath: file.workingCopyPath,
        pdfSrc: file.pdfSrc,
        publishPdfSource: file.publishPdfSource,
        hasView: () => views.viewPorts.value.size > 0,
        running: pdfDocumentSessionSlot.running,
        release: pdfDocumentSessionSlot.release,
    });

    const unencryptedSaveNotice = useUnencryptedSaveNotice();
    const getSourcePdfData = createPdfSourceDataReader({
        pdfData: file.pdfData,
        workingCopyPath: file.workingCopyPath,
        documentRevisionToken: file.documentRevisionToken,
    });
    const saveService = {
        getSourcePdfData,
        ...useWorkspaceSaveService({
            status: {
                isSaving,
                isSavingAs,
            },
            document: {
                sessionKey: computed(() => controller.snapshot.value.identity.documentSessionKey),
                workingCopyPath: file.workingCopyPath,
                originalPath: file.originalPath,
                revisionToken: file.documentRevisionToken,
                wasEncrypted: computed(() => file.wasEncrypted.value === true),
            },
            unencryptedSaveNotice: {
                request: unencryptedSaveNotice.requestUnencryptedSaveNotice,
                suppress: computed(() => appSettings.value.suppressUnencryptedSaveNotice === true),
                updateSuppress: () => updateSetting('suppressUnencryptedSaveNotice', true),
                resetSuppress: () => {
                    appSettings.value = {
                        ...appSettings.value,
                        suppressUnencryptedSaveNotice: false,
                    };
                },
                flushSettings: saveSettings,
            },
            hasPendingUnsavedChanges,
            optimizePdfOnSaveAs: computed(() => appSettings.value.optimizePdfOnSaveAs),
            annotations: {
                dirty: annotations.annotationDirty,
                markSaved: annotations.markAnnotationSaved,
                getSaveStateToken: annotations.getAnnotationSaveStateToken,
                hasChanges: annotations.hasAnnotationChanges,
                hasPendingDeletes: () => annotations.pendingEmbeddedAnnotationDeleteCount.value > 0,
                openNoteCount: computed(() => annotations.annotationNoteWindows.value.length),
                persistOpenNotes: annotations.persistAllAnnotationNotes,
                getNoteFailurePresentation: annotations.getAnnotationNoteFailurePresentation,
            },
            metadata: {
                totalPages,
                pageLabelsDirty: metadata.pageLabelState.pageLabelsDirty,
                pageLabelRanges: metadata.pageLabelState.pageLabelRanges,
                bookmarksDirty: metadata.bookmarkState.bookmarksDirty,
                bookmarkItems: metadata.bookmarkState.bookmarkItems,
                openingPageDirty: metadata.openingPageState.openingPageDirty,
                openingPage: metadata.openingPageState.openingPage,
                untitledBookmarkLabel: t('bookmarks.untitled'),
                markPageLabelsSaved: metadata.pageLabelState.markPageLabelsSaved,
                getPageLabelsSaveStateToken: metadata.pageLabelState.getPageLabelsRevision,
                markBookmarksSaved: metadata.bookmarkState.markBookmarksSaved,
                getBookmarksSaveStateToken: metadata.bookmarkState.getBookmarksRevision,
                markOpeningPageSaved: metadata.openingPageState.markOpeningPageSaved,
                getOpeningPageSaveStateToken: metadata.openingPageState.getOpeningPageRevision,
            },
            pdf: {
                document: pdfDocument,
                viewer: pdfViewerRef,
                // Every view's open text editors; it resolves once the store holds their drafts.
                commitEditorsForSave: pdfDocumentAnnotations.commitPendingDraftsForSave,
                // A Save reads the PDF after a revision published outside its turn has loaded, however that ended.
                // Inside Save's lease, republish a revision whose job an active close release ended while keeping the
                // release active for Save's own adoption (#1598).
                runSaveTransaction: async (request) => {
                    if (views.viewPorts.value.size) {
                        jobReleaser.republishForSave();
                        await pdfDocumentSessionSlot.running()?.finished;
                    }
                    return (
                        pdfViewerRef.value?.runSaveTransaction(request) ?? Promise.reject(new Error('Missing PDF viewer save transaction'))
                    );
                },
                getSourceData: getSourcePdfData,
            },
            persistence: {
                validatePdfPath: (path) => getDocumentPdfCapability().validatePdfPath(path, { purpose: 'save' }),
                saveWorkingCopy: file.saveWorkingCopy,
                saveAs: file.saveWorkingCopyAs,
                ...(file.repairWorkingCopy ? { repairWorkingCopy: file.repairWorkingCopy } : {}),
                ...(file.optimizeWorkingCopy ? { optimizeWorkingCopy: file.optimizeWorkingCopy } : {}),
                ...(file.optimizeWorkingCopyAsCopy ? { optimizeWorkingCopyAsCopy: file.optimizeWorkingCopyAsCopy } : {}),
                trySavePdfNativeMutations: file.trySavePdfNativeMutations,
                getWorkingCopySize: async (path) => (await getDocumentFilesCapability().statFile(path)).size,
            },
            shapes: {
                hasChanges: () => hasViewerShapeChanges(pdfViewerRef.value),
                hasManagedShapes: () => (pdfViewerRef.value?.getAllShapes().length ?? 0) > 0,
            },
            lifecycle: {
                loadRecentFiles: () => void file.loadRecentFiles(),
                acceptAdoption: (adoption) =>
                    views.viewPorts.value.size
                        ? adoption.then((outcome) => outcome.status === 'presented' && resetSearchCaches())
                        : undefined,
                commitDrafts: recovery.commitDrafts,
            },
            runWithDocumentOperationLease: runExclusive,
            isMutationLocked,
            failureSurface: failure,
        }),
    };
    const driver = useWorkspaceDocumentDriver({
        djvuSourcePath: file.djvuSourcePath,
        isDjvuMode: file.isDjvuMode,
        pdfSrc: file.pdfSrc,
        workingCopyPath: file.workingCopyPath,
        save: {
            save: saveService.handleSave,
            saveAs: saveService.handleSaveAs,
            saveAsDjvuProjection: () => file.ensureDjvuPdfProjection('save-as-pdf'),
        },
        pendingDocumentPath: pendingDocumentPath,
    });
    const sourceCapabilitiesKey = computed<string | null>(() => {
        const active = driver.activeDocumentDriver.value;
        if (!active) {
            return null;
        }
        const path = active.source.path;
        if (active.source.kind === 'djvu' && !path) {
            return null;
        }
        return `${active.id}:${path ?? ''}`;
    });
    function reportSourceCapabilities(sourceKey: string | null, capabilities: IDocumentSourceCapabilities) {
        if (sourceKey === null || sourceKey !== sourceCapabilitiesKey.value) {
            return;
        }
        sourceCapabilitiesReceipt.value = {
            sourceKey,
            capabilities,
        };
    }
    const sourceCapabilities = computed<IDocumentSourceCapabilities>(() => {
        const active = driver.activeDocumentDriver.value;
        if (!active) {
            return EMPTY_SOURCE_CAPABILITIES;
        }
        const receipt = sourceCapabilitiesReceipt.value;
        if (receipt && receipt.sourceKey === sourceCapabilitiesKey.value) {
            return receipt.capabilities;
        }
        return active.view.defaultSourceCapabilities ?? EMPTY_SOURCE_CAPABILITIES;
    });
    useShutdownSaveFlushReporting({
        workingCopyPath: file.workingCopyPath,
        hasPendingUnsavedChanges,
        flushAdditionalState: async () => {
            await saveSettings();
            await flushScanCleanupDocumentPreferencesStore();
            await flushScanCleanupPreferencesStore();
        },
    });
    const printableSource = createPrintableSourceDataResolver({
        hasPendingUnsavedChanges,
        pdfViewerRef,
        save: saveService,
        workingCopyPath: file.workingCopyPath,
        originalPath: file.originalPath,
        documentRevisionToken: file.documentRevisionToken,
        runWithDocumentOperationLease: runExclusive,
    });
    const save = {
        ...saveService,
        ...useWorkspacePdfShare({
            share: getDocumentPdfSharer(),
            activeTabId: computed(() => activeView.value?.tabId),
            fileName: file.fileName,
            workingCopyPath: file.workingCopyPath,
            wasEncrypted: file.wasEncrypted,
            prepareDrafts: async () => {
                await pdfDocumentAnnotations.commitPendingDraftsForSave({ joinRead: true });
                await recovery.commitDrafts('reported');
                return annotations.persistAllAnnotationNotes();
            },
            hasAnnotationDrafts: () => annotations.getAnnotationNoteDraftsChangeSignature().length > 0,
            runWithDocumentOperationLease: runExclusive,
            readMutationFrontier: controller.readMutationFrontier,
            createPrintableSourceBlob: printableSource.createPrintableSourceBlob,
            reportFailure: (cause) =>
                presentFailureToast({
                    ...captureFailureForPresentation({
                        code: 'RENDERER_WORKSPACE_OPERATION_FAILED',
                        local: { source: 'workspace', message: 'Failed to share PDF', cause },
                    }),
                    title: t('localPdf.shareCurrentFailed'),
                }),
        }),
        canSave: computed(() => !isMoving.value && saveService.canSave.value),
        isSaving,
        isSavingAs,
        hasPendingUnsavedChanges,
        // An agent's Save learns the revision it committed, not whichever is current afterwards.
        handleSave: driver.handleSave,
        handleSaveAs: driver.handleSaveAs,
        optimizeDialog: useDocumentWorkspaceOptimizeDialog(saveService, controller.readMutationFrontier),
    };

    const textReview = useTextReview(file.workingCopyPath);
    const docx = useDocxExport();
    let docxExportCancellationVersion = 0;
    function cancelDocxExport() {
        docxExportCancellationVersion += 1;
        docx.cancelDocxExport();
    }
    // A failed export opens the OCR panel of the view that started it.
    async function handleExportDocx(selectedLanguages?: string[], onFailed?: () => void, selection?: TPageSelection) {
        if (docx.isExportingDocx.value) {
            cancelDocxExport();
            return;
        }
        const cancellationVersion = docxExportCancellationVersion;
        const exported = await runExclusive('docx-export', () =>
            docx.exportDocx({
                workingCopyPath: file.workingCopyPath.value,
                documentRevisionToken: file.documentRevisionToken.value,
                pdfDocument: pdfDocument.value,
                textOptions: { reviewPage: textReview.snapshot(), ...(selection ? { selection } : {}) },
                ...(selectedLanguages === undefined ? {} : { selectedLanguages }),
            }),
        );
        if (!exported && docx.docxExportError.value !== null && cancellationVersion === docxExportCancellationVersion) {
            onFailed?.();
        }
    }
    const exportWorkflow = useWorkspaceExport({
        workingCopyPath: file.workingCopyPath,
        exportTargets: {
            imageTarget: computed(() => driver.activeDocumentDriver.value?.operations.export.imageTarget ?? null),
            multiPageTiffTarget: computed(() => driver.activeDocumentDriver.value?.operations.export.multiPageTiffTarget ?? null),
        },
        documentRevisionToken: file.documentRevisionToken,
        totalPages,
        hasUnsavedChanges: hasPendingUnsavedChanges,
        ensureWorkingCopyFreshForRead: saveService.saveForExternalRead,
        runWithDocumentOperationLease: runExclusive,
    });

    const pdfHistory = usePdfHistory({
        documentRevisionToken: file.documentRevisionToken,
        runWithDocumentOperationLease: runExclusive,
        isHistoryBusy: computed(() => controller.operationLease.activeKind.value === 'history'),
        prepareReload: views.prepareReload,
        isAnySaving: saveService.isAnySaving,
        prepareHistory: pdfDocumentAnnotations.commitPendingDraftsForSave,
        mapHistoryPage: file.mapHistoryPage,
        canUndo: metadata.workspaceUndoTimeline.canUndoTimeline,
        canRedo: metadata.workspaceUndoTimeline.canRedoTimeline,
        nextUndoSource: metadata.workspaceUndoTimeline.nextUndoSource,
        nextRedoSource: metadata.workspaceUndoTimeline.nextRedoSource,
        workingCopyPath: file.workingCopyPath,
        clearOcrCache,
        undoHistory: metadata.workspaceUndoTimeline.undoTimeline,
        redoHistory: metadata.workspaceUndoTimeline.redoTimeline,
        isMutationLocked,
    });
    const hasOpenDocument = computed(
        () =>
            file.hasPdf.value ||
            (driver.activeDocumentDriver.value?.capabilities.closeableDocument === true &&
                driver.activeDocumentDriver.value.source.path !== null),
    );
    const preparePageOperationWorkingCopy = () =>
        metadata.runWithPreservedMetadataReload(
            saveService.createPageMutationWriterSave({
                waitForPdfReload: () => views.prepareReload().promise,
                reloadWorkingCopyRevision: file.reloadWorkingCopyRevision,
            }),
        );
    const pageOps = usePageOpsHandlers({
        workingCopyPath: file.workingCopyPath,
        documentRevisionInfo: file.documentRevisionInfo,
        pageLabels: metadata.pageLabelState.pageLabels,
        pageLabelRanges: metadata.pageLabelState.pageLabelRanges,
        pageLabelsResolved: metadata.pageLabelState.pageLabelsResolved,
        whenPageLabelsSettled: metadata.pageLabelState.whenPageLabelsSettled,
        bookmarkItems: metadata.bookmarkState.bookmarkItems,
        bookmarksResolved: metadata.bookmarkState.bookmarksResolved,
        views,
        totalPages,
        commitPdfEditors: pdfDocumentAnnotations.commitPendingDraftsForSave,
        // The rotation changes the geometry the views share; each previews it.
        beginPageRotationPreview: async (pages, rotationDelta) => {
            if (pdfDocumentSessionSlot.session.value?.beginPageMutationRotationPreview(pages, rotationDelta)) {
                await nextTick();
            }
        },
        // Every view shows this document's thumbnails.
        invalidateThumbnailPages: (...args) => views.forEachView((port) => port.view.requestThumbnailInvalidation(...args)),
        onExportPages: (pages) => void exportWorkflow.handleExportImages(pages),
        canMutatePages: computed(() => sourceCapabilities.value.pageEdits && !isMutationLocked.value),
        ensureHistoryBaselineForMutation: file.ensureHistoryBaselineForMutation,
        saveAnnotationsForPageMutation: preparePageOperationWorkingCopy,
        reloadWorkingCopyIntoHistory: file.reloadWorkingCopyIntoHistory,
        // Page operations already own the lease. Preparing their input must
        // leave the original and the user's Save/Discard decision untouched.
        ensureWorkingCopyFreshForRead: preparePageOperationWorkingCopy,
        clearOcrCache,
        resetSearchCache: resetSearchCaches,
        runWithDocumentOperationLease: (kind, operation) => runAfterDrafts(kind, () => metadata.runWithPreservedMetadataReload(operation)),
    });
    const print = useWorkspacePrint({
        totalPages,
        sourcePdf: file.pdfSrc,
        workingCopyPath: file.workingCopyPath,
        printPath: computed(() => driver.activeDocumentDriver.value?.operations.print.path ?? null),
        fileName: file.fileName,
        hasPendingUnsavedChanges,
        hasPendingPrintSerializationChanges: annotations.hasUnsavedAnnotationChanges,
        ensurePrintReady: async () => !annotations.hasOpenAnnotationNotes.value || annotations.persistAllAnnotationNotes(),
        ...printableSource,
        preparePrintSource: (
            payload: IWorkspaceDriverPrintRequest,
            options?: {
                onNativePrintHandoffStart?: () => void;
                signal?: AbortSignal;
            },
        ) =>
            driver.activeDocumentDriver.value?.run({
                kind: 'prepare-print',
                request: payload,
                fileName: file.fileName.value,
                sourceCapabilities: sourceCapabilities.value,
                ...options,
            }) ??
            Promise.resolve({
                status: 'unavailable' as const,
                capability: 'print' as const,
            }),
    });

    const splitPayload = useWorkspaceSplitPayload({
        pdfSrc: file.pdfSrc,
        isDjvuMode: file.isDjvuMode,
        djvuSourcePath: file.djvuSourcePath,
        totalPages,
        fileName: file.fileName,
        originalPath: file.originalPath,
        workingCopyPath: file.workingCopyPath,
        hasPendingTabChanges: hasPendingUnsavedChanges,
        requiresSaveAsOnFirstSave: file.requiresSaveAsOnFirstSave,
        pdfViewerRef,
        pdfData: file.pdfData,
        // A split restore reopens its payload as the tab's open transaction.
        openFileWithViewerLifecycle: file.openFileInDocumentTransaction,
        prepareViewReload: views.prepareViewReload,
        documentRevisionToken: file.documentRevisionToken,
        getNativeSaveTransactionOptions: saveService.getNativeSaveTransactionOptions,
        runWithDocumentOperationLease: runExclusive,
    });

    const { ocr, applyCorrection, resetDocumentPresentation } = useWorkspaceDocumentLifecycleEffects({
        documentAnnotations: pdfDocumentAnnotations,
        totalPages,
        // The OCR panel opens in the toolbar of the active tab.
        ocrCurrentPage: () => activeView.value?.view.currentPage.value ?? 1,
        views,
        pdfSrc: file.pdfSrc,
        workingCopyPath: file.workingCopyPath,
        documentRevisionInfo: file.documentRevisionInfo,
        documentRevisionToken: file.documentRevisionToken,
        pdfConformanceProfile: file.pdfConformanceProfile,
        pdfDocument,
        pdfError: file.pdfError,
        clearViews: () =>
            views.forEachView((port) => {
                port.view.pdfDocument.value = null;
                port.view.showSidebar.value = false;
                port.view.showTextReview.value = false;
                port.view.resetSelectedPages?.();
                port.annotationTool.value = 'none';
            }),
        annotationComments: annotations.annotationComments,
        annotationActiveCommentStableKey: annotations.annotationActiveCommentStableKey,
        annotationEditorState: annotations.annotationEditorState,
        metadata,
        resetAnnotationTracking: annotations.resetAnnotationTracking,
        resetSearchCache: resetSearchCaches,
        closeSearch: () => views.forEachView((port) => port.search.closeSearch()),
        closeContextMenus: () =>
            views.forEachView((port) => {
                port.closeAnnotationContextMenu();
                port.pageContextMenu.closePageContextMenu();
            }),
        closeAllAnnotationNotes: annotations.closeAllAnnotationNotes,
        // OCR waits for document writers; a background recovery copy only reads.
        isBusy: computed(() => controller.operationLease.isForegroundBusy.value || saveService.isAnySaving.value),
        clearOcrCache,
        ensureHistoryBaselineForMutation: file.ensureHistoryBaselineForMutation,
        reloadWorkingCopyIntoHistory: file.reloadWorkingCopyIntoHistory,
        runWithDocumentOperationLease: runAfterDrafts,
    });

    // The jobs running on this document, read from their owners' own state. Each pane's activity chip shows the
    // 'chip' rows and every tab of the document shows a busy mark while the list is not empty.
    const pageOperationActivity = usePageOperationActivity(pageOps, t);
    const documentActivity = computed<readonly IDocumentActivity[]>(() =>
        [
            describeOcrActivity(ocr, t),
            pageOperationActivity.value,
            describeRasterExportActivity(exportWorkflow.runningExport.value, exportWorkflow.cancelExport, t),
            describeDocxExportActivity(docx.isExportingDocx.value, cancelDocxExport, t),
            describePrintPreparationActivity(print.isPrintPreparationShown.value, print.cancelPrintPreparation, t),
            describeSharePdfActivity(save.isSharingPdf.value, save.canCancelSharePdf.value ? save.cancelSharePdf : undefined, t),
            describeScanCleanupActivity(file.workingCopyPath.value, totalPages.value, t),
            describeOptimizeActivity(save.optimizeDialog, t),
            describeSaveWaitActivity(isWaitingForOriginalCheck.value, t),
            describeDjvuConversionActivity(file.conversionState.value, () => void file.handleDjvuCancel(), t),
        ].filter(isNotNil),
    );

    // Every view of the document shows this, whether or not its workspace is mounted.
    const editState = computed<TDocumentEditState>(() => ({
        canSave: !isMutationLocked.value && save.canSave.value,
        canUndo: !isMoving.value && !isMutationLocked.value && pdfHistory.canUndo.value,
        canRedo: !isMoving.value && !isMutationLocked.value && pdfHistory.canRedo.value,
        isMutationLocked: isMutationLocked.value,
        isSaving: isSaving.value,
        isSavingAs: isSavingAs.value,
        isAnySaving: saveService.isAnySaving.value,
        isHistoryBusy: pdfHistory.isHistoryBusy.value,
    }));
    // The authored state includes edits made while already dirty and drafts
    // outside the store. Parsed clean annotations are projections of the bytes.
    // The controller adds the revision and running operation it owns.
    controller.bindMutationFrontier({
        read: () =>
            JSON.stringify({
                annotations: pdfDocumentAnnotations.application.value.store
                    .dirtyEntities()
                    .map((entity) => [entity.identity.id, entity.revision, entity.deleted]),
                textBoxDrafts: [...pdfDocumentAnnotations.textBoxDrafts],
                noteDrafts: annotations.getAnnotationNoteDraftsChangeSignature(),
                metadata: metadata.captureRecovery(),
            }),
        isDirty: () => hasPendingUnsavedChanges.value,
        edit: () => editState.value,
        prepare: async (assertCurrent) => {
            await pdfDocumentAnnotations.commitPendingDraftsForSave().then(assertCurrent);
            await recovery.commitDrafts().then(assertCurrent);
            if (!(await annotations.persistAllAnnotationNotes())) {
                throw new Error(t('tabs.transferErrors.restoreFailed'));
            }
        },
        close: async (assertCurrent) => {
            await file.handleDjvuCancel();
            // No await separates the final authored-state check from clearing the
            // source. The ordinary close's admission and view hooks belong to its UI.
            assertCurrent();
            await file.closeFile();
        },
        // An accepted close re-arms each view's surface for Start and discards
        // Scan Cleanup's settings for the source it leaves, keyed as they are
        // now; hiding or evicting a view does not.
        retire: () => {
            sourceCapabilitiesReceipt.value = null;
            views.forEachView((port) => {
                if (port.openSurface.snapshot.value.phase !== 'idle') {
                    port.openSurface.reset();
                }
            });
            void discardScanCleanupDocumentState(file.documentKey.value, scanCleanupSource.sha256.value).catch((error: unknown) => {
                BrowserLogger.warn('scan-cleanup', 'Failed to discard saved cleanup settings', error);
                presentFailureToast({
                    ...captureFailureForPresentation({
                        code: 'RENDERER_WORKSPACE_OPERATION_FAILED',
                        local: { source: 'scan-cleanup', message: 'Failed to discard saved cleanup settings', cause: error },
                    }),
                    title: t('errors.settings.save'),
                });
            });
        },
        // Close and window close end the document's jobs so no reader holds their decision (#1598).
        release: jobReleaser.begin,
    });

    return {
        controller,
        isMoving,
        isMutationLocked,
        isOpeningDocument,
        pendingDocumentPath,
        pendingDjvuDocumentOpen,
        sourceCapabilities,
        sourceCapabilitiesKey,
        reportSourceCapabilities,
        failure,
        file,
        driver,
        viewerCapabilities: computed(() => driver.activeDocumentDriver.value?.capabilities),
        metadata,
        annotations,
        recovery,
        pdfDocumentAnnotations,
        pdfDocumentSessionSlot,
        saveService,
        isWaitingForOriginalCheck,
        save,
        exportWorkflow,
        docx,
        textReview: { ...textReview, applyCorrection: applyCorrection.bind(null, preparePageOperationWorkingCopy) },
        docxExport: {
            error: docx.docxExportError,
            isExporting: docx.isExportingDocx,
            handleExportDocx,
            cancel: cancelDocxExport,
        },
        history: pdfHistory,
        editState,
        documentActivity,
        hasOpenDocument,
        pageOps,
        print,
        splitPayload,
        ocr,
        views,
        scanCleanupSource,
    };
};
export type TDocumentContext = ReturnType<typeof createDocumentContext>;

const documentContextKey: InjectionKey<TDocumentContext> = Symbol('documentContext');

export const provideDocumentContext = (context: TDocumentContext) => {
    provide(documentContextKey, context);
};

export const useDocumentContext = () => {
    const context = inject(documentContextKey);
    if (!context) {
        throw new Error('useDocumentContext needs a DocumentWorkspace ancestor.');
    }
    return context;
};

export type TDocumentContextRegistry = Map<IWorkspaceDocumentController, TDocumentContext>;
const documentContextRegistryKey: InjectionKey<TDocumentContextRegistry> = Symbol('documentContextRegistry');

/** The document contexts the editor panes host, by controller; views find theirs here. */
export const provideDocumentContextRegistry = () => {
    const existing = getCurrentInstance() ? inject(documentContextRegistryKey, null) : null;
    if (existing) {
        return existing;
    }
    const registry: TDocumentContextRegistry = shallowReactive(new Map());
    provide(documentContextRegistryKey, registry);
    return registry;
};

export const useOptionalDocumentContextRegistry = (): ReadonlyMap<IWorkspaceDocumentController, TDocumentContext> | null =>
    getCurrentInstance() ? inject(documentContextRegistryKey, null) : null;

export const useDocumentContextRegistry = () => {
    const registry = inject(documentContextRegistryKey);
    if (!registry) {
        throw new Error('A document context needs an EditorPanesHost ancestor.');
    }
    return registry;
};
