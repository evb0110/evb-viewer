import type {Ref} from 'vue';
import {SavePublicationError} from '@document-store/documentDirectory';
import type {TDocumentCommitReceipt} from '@app/types/workspaceExpose';
import type {IDocumentOperationOwnership} from '@app/types/documentOperationKind';
import type {TDocumentRef} from '@contracts/documentRef';
import type {TDocumentRevisionToken} from '@contracts/documentRevision';
import {isRecord} from '@contracts/runtimeGuards';
import {findSerializableErrorEnvelope, SERIALIZABLE_ERROR_ENVELOPE_SCHEMA} from '@contracts/serializableError';
import {createRequestId, type TRequestId} from '@contracts/shared';
import type {ExpectedOutcome} from '@contracts/diagnostics/failureReceipt';
import {getFailureReceipt} from '@contracts/diagnostics/failureReceipt';
import {isFailurePresentation} from '@app/composables/useFailureToast';
import type {
    IDocumentMutationRevisionOptions,
    IPdfOptimizeCandidateResult,
    IPdfOptimizeInspection,
    IPdfOptimizeOptions,
    IPdfOptimizeResult,
    TPreparedPdfOptimizeCopy,
} from '@contracts/electronApiDocuments';
import {pick} from 'es-toolkit';
import {isAbortError} from '@contracts/isAbortError';
import {getDocumentMutationErrorPayload, isStaleRevisionError} from '@contracts/documentMutationErrors';
import type {IPdfViewerSaveTransactionResult, INativePdfMutationProjection} from '@app/modules/pdf-viewer/public';
import {BrowserLogger} from '@app/utils/browserLogger';
import {getErrorMessage} from '@app/utils/error';
import {toPdfDateString} from '@app/utils/pdfDate';
import {getDocumentFilesCapability, getDocumentPdfCapability, getDocumentWorkingCopyCapability} from '@app/utils/platformDocuments';
import {getPdfLosslessOptimizationSkipReason} from '@pdf-core/pdfConformanceHelpers';
import type {IPdfAnnotationParseResult} from '@contracts/pdfAnnotationParseTypes';
import {committedAffectedPageIndices} from '@app/modules/pdf-viewer/public';
import type {
    TWorkspaceFailureSurface,
    TWorkspaceSaveFailureReason,
} from '@app/modules/workspace-shell/composables/useWorkspaceFailureSurface';
import {useWorkspaceFailureSurface} from '@app/modules/workspace-shell/composables/useWorkspaceFailureSurface';
import type {
    ISaveCompletionPolicy,
    TWorkspaceSaveAbort,
    TWorkspaceSaveExecutionResult,
} from '@app/modules/workspace-shell/composables/file-operations/workspaceSaveExecutionResult';
import {
    abortReasonForPersistResult,
    notSavedAfterWrite,
    notSavedBeforeWrite,
    workingCopySaveResult,
} from '@app/modules/workspace-shell/composables/file-operations/workspaceSaveExecutionResult';
import {unencryptedSaveNoticeGate} from '@app/modules/workspace-shell/composables/file-operations/unencryptedSaveNoticeGate';
import {nowMs, timedSavePhase} from '@app/modules/workspace-shell/composables/file-operations/workspaceSaveTiming';
import {
    captureBaseline,
    collectDirtyState,
    isSaveAsRequest,
    resolveOperationKind,
} from '@app/modules/workspace-shell/composables/file-operations/workspaceSaveState';
import {
    buildSaveTransactionRequest,
    completeSuccessfulSaveState,
    createPageMutationWriterSave,
    createWorkspaceSavePlan,
    getNativeSaveTransactionOptions,
    getCompletionBaseline,
    getSaveMode,
    isTargetCurrent,
} from '@app/modules/workspace-shell/composables/file-operations/workspaceSaveExecutionSupport';
import type {
    IWorkspaceSaveDependencies,
    IWorkspaceSaveTarget,
    TWorkspaceSavePlan,
    TWorkspaceSaveRequest,
} from '@app/modules/workspace-shell/composables/file-operations/workspaceSaveExecutionSupport';
export {createWorkspaceSavePlan} from '@app/modules/workspace-shell/composables/file-operations/workspaceSaveExecutionSupport';
export type {
    IWorkspaceSaveDependencies,
    IWorkspaceSaveDirtyState,
    TWorkspaceSaveRequest,
} from '@app/modules/workspace-shell/composables/file-operations/workspaceSaveExecutionSupport';

/** The clean document revision an optimized candidate was made from. */
export interface IOptimizedPdfCandidateBinding {
    sessionKey: string | null;
    sessionPath: TDocumentRef;
    revisionToken: TDocumentRevisionToken | null;
    editGeneration: number;
}

export type TReadyPdfOptimizeCandidate = Extract<IPdfOptimizeCandidateResult, {outcome: 'ready'}>;

/** A staged candidate and the revision it belongs to. */
export interface IOptimizedPdfCandidateSession extends IOptimizedPdfCandidateBinding {
    candidate: TReadyPdfOptimizeCandidate;
}

export type TOptimizedPdfCandidatePrepareOutcome =
    | {
          status: 'ready';
          session: IOptimizedPdfCandidateSession;
      }
    /** The platform made no candidate: not smaller, or not valid. */
    | {
          status: 'declined';
          result: Exclude<IPdfOptimizeCandidateResult, {outcome: 'ready'}>;
      }
    /** The document changed, or its unsaved edits could not be saved first. */
    | {status: 'stale'}
    | {status: 'cancelled'}
    | {status: 'unavailable'};

export type TOptimizedPdfCandidateSaveOutcome =
    /** The copy is on disk; `adoptionFailed` when the tab could not switch to it. */
    | {
          outcome: 'saved';
          result: IPdfOptimizeResult;
          adoptionFailed: boolean;
      }
    /** The reader closed the picker; the candidate stays ready. */
    | {outcome: 'cancelled'}
    /** The document changed since the candidate was made; nothing was written. */
    | {outcome: 'stale'}
    /** This candidate is already being saved. */
    | {outcome: 'busy'}
    /** Writing failed; the save flow reported why. */
    | {outcome: 'failed'};

type TInternalWorkspaceSaveExecutionResult =
    | (Extract<TWorkspaceSaveExecutionResult, {status: 'saved'}> & {
          /** Working path and revision captured for post-publication read-back, including Save As paths that omit `documentRevision`. */
          capturedWorkingPath?: TDocumentRef;
          capturedRevisionToken?: TDocumentRevisionToken;
          /** True when the document held the committed revision right after publication, then post-publish read-back failed or became stale. */
          readBackDeferredCommitHeld?: true;
      })
    | Exclude<TWorkspaceSaveExecutionResult, {status: 'saved'}>;

function extractSavePublicationOutcome(error: unknown): {
    externalWriteCommitted: boolean | null;
    message?: string;
} | null {
    const envelope = findSerializableErrorEnvelope(error, SERIALIZABLE_ERROR_ENVELOPE_SCHEMA);
    if (envelope?.code === 'save-publication-outcome' && isRecord(envelope.details)) {
        const committed = envelope.details.externalWriteCommitted;
        if (typeof committed === 'boolean' || committed === null) {
            return {
                externalWriteCommitted: committed,
                message: envelope.message,
            };
        }
    }
    const seen = new Set<object>();
    let candidate: unknown = error;
    while (candidate !== null && candidate !== undefined && typeof candidate === 'object') {
        if (seen.has(candidate)) {
            return null;
        }
        seen.add(candidate);
        if (candidate instanceof SavePublicationError) {
            return {externalWriteCommitted: candidate.externalWriteCommitted};
        }
        if (
            'externalWriteCommitted' in candidate &&
            (typeof candidate.externalWriteCommitted === 'boolean' || candidate.externalWriteCommitted === null)
        ) {
            return {externalWriteCommitted: candidate.externalWriteCommitted};
        }
        candidate = 'cause' in candidate ? candidate.cause : null;
    }
    return null;
}

const SLOW_SAVE_TOTAL_WARN_MS = 10_000;

type TSingleWriterSaveTransaction = IPdfViewerSaveTransactionResult & {
    /** False when a parse of some pages cannot replace the store; nothing changed. */
    replaceFromDocument?: (result: IPdfAnnotationParseResult, deletedReplyRefs?: readonly string[]) => boolean;
    affectedPageIndices?: readonly number[];
};

async function validateWorkingCopy(
    plan: TWorkspaceSavePlan,
    deps: IWorkspaceSaveDependencies,
): Promise<TWorkspaceSaveFailureReason | null> {
    const expectedWorkingPath = plan.target.expectedWorkingPath;
    if (!expectedWorkingPath) {
        return 'persist-rejected';
    }
    if (deps.document.workingCopyPath.value !== expectedWorkingPath) {
        return 'document-changed';
    }
    const validation = await timedSavePhase(
        'validate-pdf-path',
        () => deps.persistence.validatePdfPath(expectedWorkingPath),
        (result) => ({
            isValid: result.isValid,
            warningCount: result.warnings.length,
            errorCount: result.errors.length,
        }),
    );
    if (!validation.isValid) {
        BrowserLogger.warn('workspace', 'Save aborted because PDF validation failed', {
            errors: validation.errors,
            warnings: validation.warnings,
        });
        return 'validation-rejected';
    }
    if (!isTargetCurrent(plan, deps)) {
        return 'document-changed';
    }
    deps.failureSurface?.reportSaveValidationLimitation(validation);
    return null;
}

async function executeWorkingCopySave(
    plan: Extract<TWorkspaceSavePlan, {kind: 'serialized'}>,
    deps: IWorkspaceSaveDependencies,
    completion: Partial<ISaveCompletionPolicy> = {},
): Promise<TWorkspaceSaveExecutionResult> {
    const validationFailure = await validateWorkingCopy(plan, deps);
    if (validationFailure) {
        return notSavedBeforeWrite(validationFailure, plan.target.expectedRevisionToken);
    }
    const opts = {
        preserveLoadedSource: plan.body.preserveLoadedSource,
        saveMode: getSaveMode(plan),
        expectedWorkingPath: plan.target.expectedWorkingPath,
        expectedDocumentRevisionToken: plan.target.expectedRevisionToken,
    };
    const persisted =
        plan.destination === 'save-as'
            ? await timedSavePhase('persist-save_as-working-copy', () =>
                  deps.persistence.saveAs(undefined, {
                      ...opts,
                      optimizeLossless: plan.request.kind === 'save-as' && plan.request.optimizeLossless,
                  }),
              )
            : await timedSavePhase('persist-save-working-copy', () => deps.persistence.saveWorkingCopy(opts));
    return workingCopySaveResult(persisted, completion);
}

async function executeNativeWorkingCopySave(
    plan: Extract<TWorkspaceSavePlan, {kind: 'native-working-copy'}>,
    deps: IWorkspaceSaveDependencies,
): Promise<TWorkspaceSaveExecutionResult> {
    if (!plan.target.expectedWorkingPath || !isTargetCurrent(plan, deps)) {
        return notSavedBeforeWrite('document-changed', plan.target.expectedRevisionToken);
    }
    const persist = plan.operation === 'repair' ? deps.persistence.repairWorkingCopy : deps.persistence.optimizeWorkingCopy;
    if (!persist) {
        return notSavedBeforeWrite('capability-unavailable', plan.target.expectedRevisionToken);
    }
    const persisted = await timedSavePhase(`persist-save-native-working-copy-${plan.operation}`, () =>
        persist({
            saveMode: getSaveMode(plan),
            expectedWorkingPath: plan.target.expectedWorkingPath,
            expectedDocumentRevisionToken: plan.target.expectedRevisionToken,
        }),
    );
    return workingCopySaveResult(persisted);
}

async function persistNativeMutationProjection(
    plan: Extract<TWorkspaceSavePlan, {kind: 'native-mutation' | 'staged-repair'}>,
    projection: INativePdfMutationProjection,
    deps: IWorkspaceSaveDependencies,
    verifyPathBeforeExpose?: (path: TDocumentRef, knownSize: number) => Promise<void>,
    assertBeforeExpose?: () => Promise<void> | void,
    workingCopyOnly = false,
) {
    if (!isTargetCurrent(plan, deps) || !plan.target.expectedWorkingPath) {
        return null;
    }
    const opts = {
        saveMode: getSaveMode(plan),
        preserveLoadedSource: true,
        expectedWorkingPath: plan.target.expectedWorkingPath,
        expectedDocumentRevisionToken: plan.target.expectedRevisionToken,
        modifiedAt: toPdfDateString(new Date()),
        ...(workingCopyOnly ? {workingCopyOnly: true as const} : {}),
        ...(plan.request.kind === 'save-as' && plan.request.optimizeLossless ? {optimizeLossless: true} : {}),
        ...(verifyPathBeforeExpose ? {verifyPathBeforeExpose} : {}),
        ...(assertBeforeExpose ? {assertBeforeExpose} : {}),
    };
    const placedImageGeometryUpdates = projection.placedImageGeometryUpdates ?? [];
    const mutations =
        placedImageGeometryUpdates.length > 0 && projection.mutations.placedImageGeometryUpdates === undefined
            ? {
                  ...projection.mutations,
                  placedImageGeometryUpdates,
              }
            : projection.mutations;
    return timedSavePhase(projection.phase, () => deps.persistence.trySavePdfNativeMutations(mutations, opts));
}

async function executeNativeMutationSave(
    plan: Extract<TWorkspaceSavePlan, {kind: 'native-mutation'}>,
    deps: IWorkspaceSaveDependencies,
): Promise<TInternalWorkspaceSaveExecutionResult> {
    const saveTransaction = (await deps.pdf.runSaveTransaction(
        buildSaveTransactionRequest(plan, deps, plan.serializedFallback, {allowNativeMutationPlan: true}),
    )) as TSingleWriterSaveTransaction;
    const projection = saveTransaction.nativeMutationProjection;
    if (!projection && saveTransaction.verifiedUnchangedWorkingCopy === true) {
        await saveTransaction.assertAnnotationSaveCurrent?.();
        const result = await executeWorkingCopySave(
            {
                ...plan,
                kind: 'serialized',
                destination: plan.request.kind === 'save-as' ? 'save-as' : 'original',
                body: {
                    ...plan.serializedFallback,
                    source: 'working-copy',
                    preserveLoadedSource: true,
                },
            },
            deps,
            {markAnnotationStateSaved: true},
        );
        if (result.status === 'saved') {
            saveTransaction.commitAnnotationSave?.();
        }
        return result;
    }
    if (!projection) {
        BrowserLogger.warn('workspace', 'Native PDF save had no mutation projection', {
            failure: saveTransaction.nativeRequiredFailure ?? null,
            annotationPlan: saveTransaction.annotationSavePlan,
        });
        return notSavedBeforeWrite('native-save-required', plan.target.expectedRevisionToken);
    }

    if (Object.keys(projection.mutations).length === 0 && !projection.placedImageGeometryUpdates?.length) {
        return notSavedBeforeWrite('native-save-required', plan.target.expectedRevisionToken);
    }

    let persisted = await persistNativeMutationProjection(
        plan,
        projection,
        deps,
        saveTransaction.verifyAnnotationSavePath,
        saveTransaction.assertAnnotationSaveCurrent,
    );
    if (persisted?.nativeRefusalCode === 'too-large') {
        return notSavedBeforeWrite('too-large-for-edit', plan.target.expectedRevisionToken);
    }
    if (!persisted) {
        return notSavedBeforeWrite('native-save-required', plan.target.expectedRevisionToken);
    }
    if (!persisted.success) {
        // The revision moved: the Save committed the edits into the working copy before it failed, so they are in
        // the open document's bytes now and stay unsaved, and a later Save or Save As publishes those bytes.
        if (deps.document.revisionToken.value !== plan.target.expectedRevisionToken) {
            saveTransaction.commitAnnotationSave?.(persisted.materializedIdentityBindings, false);
        }
        return workingCopySaveResult(persisted);
    }
    const materializedIdentityBindings = persisted.materializedIdentityBindings;
    const deleteEffects = persisted.annotationDeleteEffects;
    if (plan.request.kind === 'save-as' && !persisted.didSaveAs) {
        const currentRevisionToken = deps.document.revisionToken.value;
        const saveAsPersisted = await timedSavePhase('persist-save_as-native-writer-output', () =>
            deps.persistence.saveAs(undefined, {
                saveMode: 'save_as_rewrite',
                expectedWorkingPath: plan.target.expectedWorkingPath,
                expectedDocumentRevisionToken: currentRevisionToken,
                optimizeLossless: plan.request.kind === 'save-as' && plan.request.optimizeLossless,
            }),
        );
        if (!saveAsPersisted.success) {
            return notSavedAfterWrite(abortReasonForPersistResult(saveAsPersisted), saveAsPersisted.failure);
        }
        persisted = saveAsPersisted;
    }
    saveTransaction.commitAnnotationSave?.(persisted.materializedIdentityBindings ?? materializedIdentityBindings);
    // A layer may be marked clean only if this save carried its edits; the
    // published mutations hold a key for each kind.
    const {bookmarks, pageLabels, ...annotationEdits} = projection.mutations;
    const annotationEditsWritten = Object.keys(annotationEdits).length > 0 || Boolean(projection.placedImageGeometryUpdates?.length);
    const expectedWorkingPath = persisted.didSaveAs ? deps.document.workingCopyPath.value : plan.target.expectedWorkingPath;
    // Bind read-back to the published revision.
    const committedRevisionToken = persisted.documentRevision?.token ?? deps.document.revisionToken.value;
    const stillHoldsCommittedRevision = () =>
        deps.document.sessionKey.value === plan.target.expectedDocumentSessionKey &&
        deps.document.workingCopyPath.value === expectedWorkingPath &&
        (!committedRevisionToken || deps.document.revisionToken.value === committedRevisionToken);
    const heldCommitBeforeReadBack = stillHoldsCommittedRevision();
    let readBackRefreshFailed = false;
    if (annotationEditsWritten && saveTransaction.replaceFromDocument && expectedWorkingPath && committedRevisionToken) {
        const parse = (pageIndices?: number[]) =>
            timedSavePhase(
                'parse-committed-pdf-annotations',
                () =>
                    getDocumentWorkingCopyCapability().parsePdfAnnotations(expectedWorkingPath, {
                        expectedDocumentRevisionToken: committedRevisionToken,
                        ...(pageIndices ? {pageIndices} : {}),
                    }),
                () => ({pageCount: pageIndices?.length ?? 'all'}),
            );
        const pageIndices = committedAffectedPageIndices(saveTransaction.affectedPageIndices, projection, deleteEffects);
        let readBackSkipped = false;
        const replacedPages =
            pageIndices !== undefined &&
            (await parse(pageIndices)
                .then((parsed) => {
                    if (!stillHoldsCommittedRevision()) {
                        readBackSkipped = true;
                        readBackRefreshFailed = true;
                        BrowserLogger.warn('workspace', 'Annotation read-back skipped after published save', {
                            reason: 'refresh-failed',
                            error: 'Document revision changed before annotation read-back could be applied',
                        });
                        return true;
                    }
                    return saveTransaction.replaceFromDocument!(parsed, deleteEffects?.deletedReplyRefs);
                })
                .catch((error: unknown) => {
                    if (isStaleRevisionError(error) || isAbortError(error)) {
                        readBackSkipped = true;
                        readBackRefreshFailed = true;
                        BrowserLogger.warn('workspace', 'Annotation read-back skipped after published save', {
                            reason: 'refresh-failed',
                            error: getErrorMessage(error),
                        });
                        return true;
                    }
                    BrowserLogger.warn('workspace', 'Parsing the saved pages failed; parsing the whole document', {error});
                    return false;
                }));
        if (!replacedPages && !readBackSkipped) {
            try {
                const parsed = await parse();
                if (!stillHoldsCommittedRevision()) {
                    readBackRefreshFailed = true;
                    BrowserLogger.warn('workspace', 'Annotation read-back skipped after published save', {
                        reason: 'refresh-failed',
                        error: 'Document revision changed before annotation read-back could be applied',
                    });
                } else {
                    saveTransaction.replaceFromDocument(parsed);
                }
            } catch (error) {
                readBackRefreshFailed = true;
                // The save already published and committed its annotation frontier; read-back failure is a refresh warning, not a save failure.
                BrowserLogger.warn('workspace', 'Annotation read-back failed after published save', {
                    reason: 'refresh-failed',
                    error: getErrorMessage(error),
                });
            }
        }
    }

    return {
        status: 'saved',
        persisted,
        serializedChanges: true,
        completion: {
            markAnnotationStateSaved: annotationEditsWritten,
            markBookmarksStateSaved: bookmarks !== undefined,
            markPageLabelsStateSaved: pageLabels !== undefined,
        },
        ...(expectedWorkingPath ? {capturedWorkingPath: expectedWorkingPath} : {}),
        ...(committedRevisionToken ? {capturedRevisionToken: committedRevisionToken} : {}),
        ...(readBackRefreshFailed && heldCommitBeforeReadBack ? {readBackDeferredCommitHeld: true as const} : {}),
    };
}

/** Repair stages the pending edits into the working copy, then rewrites or publishes those bytes. */
async function executeStagedRepairSave(
    plan: Extract<TWorkspaceSavePlan, {kind: 'staged-repair'}>,
    deps: IWorkspaceSaveDependencies,
): Promise<TWorkspaceSaveExecutionResult> {
    const saveTransaction = (await deps.pdf.runSaveTransaction(
        buildSaveTransactionRequest(plan, deps, plan.serializedFallback, {allowNativeMutationPlan: true}),
    )) as TSingleWriterSaveTransaction;
    const projection = saveTransaction.nativeMutationProjection;
    if (!projection) {
        return notSavedBeforeWrite('native-save-required', plan.target.expectedRevisionToken);
    }
    if (Object.keys(projection.mutations).length === 0 && !projection.placedImageGeometryUpdates?.length) {
        return notSavedBeforeWrite('native-save-required', plan.target.expectedRevisionToken);
    }

    const staged = await persistNativeMutationProjection(
        plan,
        projection,
        deps,
        saveTransaction.verifyAnnotationSavePath,
        saveTransaction.assertAnnotationSaveCurrent,
        true,
    );
    if (staged?.nativeRefusalCode === 'too-large') {
        return notSavedBeforeWrite('too-large-for-edit', plan.target.expectedRevisionToken);
    }
    if (!staged) {
        return notSavedBeforeWrite('native-save-required', plan.target.expectedRevisionToken);
    }
    if (!staged.success) {
        return notSavedAfterWrite(abortReasonForPersistResult(staged), staged.failure);
    }

    // A platform without a repair writer publishes the staged working copy.
    const publish = deps.persistence.repairWorkingCopy ?? deps.persistence.saveWorkingCopy;
    const repairedResult = await timedSavePhase('persist-repair-staged-working-copy', () =>
        publish({
            saveMode: 'rewrite',
            expectedWorkingPath: plan.target.expectedWorkingPath,
            expectedDocumentRevisionToken: deps.document.revisionToken.value,
        }),
    );
    if (!repairedResult.success) {
        return notSavedAfterWrite(abortReasonForPersistResult(repairedResult), repairedResult.failure);
    }

    saveTransaction.commitAnnotationSave?.(staged.materializedIdentityBindings);
    return {
        status: 'saved',
        persisted: repairedResult,
        serializedChanges: true,
        completion: {
            markAnnotationStateSaved: false,
            markBookmarksStateSaved: projection.mutations.bookmarks !== undefined,
            markPageLabelsStateSaved: projection.mutations.pageLabels !== undefined,
        },
    };
}

const candidateAdoptionChecks = new WeakMap<TPreparedPdfOptimizeCopy, () => boolean>();

async function executeOptimizationSave(
    plan: Extract<TWorkspaceSavePlan, {kind: 'optimization'}>,
    deps: IWorkspaceSaveDependencies,
): Promise<TWorkspaceSaveExecutionResult> {
    const validationFailure = await validateWorkingCopy(plan, deps);
    if (validationFailure) {
        return notSavedBeforeWrite(validationFailure, plan.target.expectedRevisionToken);
    }
    const persist = deps.persistence.optimizeWorkingCopyAsCopy;
    if (!persist) {
        return notSavedBeforeWrite('capability-unavailable', plan.target.expectedRevisionToken);
    }
    const isAdoptable = plan.request.preparedOptimize ? candidateAdoptionChecks.get(plan.request.preparedOptimize) : undefined;
    const persisted = await timedSavePhase('persist-optimize-copy-native-working-copy', () =>
        persist(plan.request.options, plan.request.requestId, {
            saveMode: getSaveMode(plan),
            expectedWorkingPath: plan.target.expectedWorkingPath,
            expectedDocumentRevisionToken: plan.target.expectedRevisionToken,
            ...(plan.request.onResult ? {onResult: plan.request.onResult} : {}),
            ...(plan.request.preparedOptimize ? {preparedOptimize: plan.request.preparedOptimize} : {}),
            ...(isAdoptable ? {isAdoptable} : {}),
            ...(plan.request.signal ? {signal: plan.request.signal} : {}),
        }),
    );
    return workingCopySaveResult(persisted);
}

function executeSavePlan(plan: TWorkspaceSavePlan, deps: IWorkspaceSaveDependencies): Promise<TInternalWorkspaceSaveExecutionResult> {
    if (plan.kind === 'optimization') {
        return executeOptimizationSave(plan, deps);
    }
    if (plan.kind === 'native-working-copy') {
        return executeNativeWorkingCopySave(plan, deps);
    }
    if (plan.kind === 'native-mutation') {
        return executeNativeMutationSave(plan, deps);
    }
    if (plan.kind === 'staged-repair') {
        return executeStagedRepairSave(plan, deps);
    }
    return executeWorkingCopySave(plan, deps);
}

export const useWorkspaceSaveService = (deps: IWorkspaceSaveDependencies) => {
    const failureSurface = deps.failureSurface ?? useWorkspaceFailureSurface();
    let saveOperations = 0;
    // A Save shows as saving from its request until it ends, also while the
    // lease holds it behind an earlier one.
    const pendingSaves = new Map<Ref<boolean>, number>();
    function holdIndicator(indicator: Ref<boolean>) {
        pendingSaves.set(indicator, (pendingSaves.get(indicator) ?? 0) + 1);
        indicator.value = true;
        return () => {
            const remaining = (pendingSaves.get(indicator) ?? 1) - 1;
            pendingSaves.set(indicator, remaining);
            indicator.value = remaining > 0;
        };
    }
    // Each optimization owns a signal from its submit on: the workspace going
    // away ends it at any point; once its dirty save is done it is bound to
    // that working copy, and another working copy replacing it ends it too.
    const optimizeRequests = new Map<AbortController, TDocumentRef | null>();
    onScopeDispose(() => optimizeRequests.forEach((_bound, controller) => controller.abort()), true);
    watch(deps.document.workingCopyPath, (path) =>
        optimizeRequests.forEach((bound, controller) => {
            if (bound !== null && bound !== path) {
                controller.abort();
            }
        }),
    );
    const savingCandidates = new Set<string>();
    // Candidate saves tell their outcome in the Optimize dialog, a copy saved
    // without the tab switching to it included.
    const candidateWriters = new WeakSet<TPreparedPdfOptimizeCopy>();
    function isCandidateSave(request: TWorkspaceSaveRequest) {
        return request.kind === 'optimize-copy' && request.preparedOptimize !== undefined && candidateWriters.has(request.preparedOptimize);
    }
    const acknowledgedUnencryptedSaveSessions = new Set<string>();
    const nativeSaveTransactionOptions = () => getNativeSaveTransactionOptions(deps);

    // A save that failed keeps its state until the workspace adopts a different
    // document or a fresh attempt supersedes it, so the status bar cannot
    // present an unsaved document as clean. The session and original path form
    // the document identity. Revision changes also happen during resync and
    // failed writes, so they must not clear the indicator.
    // The reset is synchronous: a queued one could land after the next attempt
    // has already reported its own failure and wipe it.
    watch(
        () => [deps.document.sessionKey.value, deps.document.originalPath.value],
        () => failureSurface.clearSaveFailure(),
        {flush: 'sync'},
    );

    async function executeSave(
        request: TWorkspaceSaveRequest,
        queuedTarget: Omit<IWorkspaceSaveTarget, 'expectedRevisionToken'>,
        onCommitted?: TDocumentCommitReceipt,
        holder?: IDocumentOperationOwnership,
    ) {
        const releaseIndicator = holdIndicator(isSaveAsRequest(request) ? deps.status.isSavingAs : deps.status.isSaving);
        const queuedTargetIsCurrent = () =>
            deps.document.sessionKey.value === queuedTarget.expectedDocumentSessionKey &&
            deps.document.originalPath.value === queuedTarget.expectedOriginalPath &&
            deps.document.workingCopyPath.value === queuedTarget.expectedWorkingPath;
        saveOperations += 1;
        const operationId = `save-${saveOperations}`;
        failureSurface.clearSaveFailure();
        const startedAtMs = nowMs();
        let saveSucceeded = false;
        let acceptance: Promise<unknown> | undefined;

        /**
         * A save outlives its own document: every failure below is reported
         * after at least one await, by which time the workspace may hold a
         * different file. Paths catch a replacement. They cannot catch a
         * reopen of the same file, so callers that have not written anything
         * yet also pin the revision token they started from; once this save
         * has written, the revision moves by design and cannot be compared.
         */
        function ownsCurrentDocument(expectedRevisionToken?: TDocumentRevisionToken | null) {
            return (
                queuedTargetIsCurrent() &&
                (expectedRevisionToken === undefined || deps.document.revisionToken.value === expectedRevisionToken)
            );
        }

        function reportSaveFailureIfCurrent(
            reason: TWorkspaceSaveFailureReason,
            options: {
                detail?: string | null;
                expectedRevisionToken?: TDocumentRevisionToken | null;
                failure?: Parameters<TWorkspaceFailureSurface['reportSaveFailure']>[3];
                diagnostics?: Parameters<TWorkspaceFailureSurface['reportSaveFailure']>[4];
            } = {},
        ) {
            if (request.kind === 'optimize-copy' && reason === 'capability-unavailable') {
                BrowserLogger.warn('workspace', 'Optimization copy is unavailable', {
                    kind: 'expected',
                    code: 'temporarily-unavailable',
                } satisfies ExpectedOutcome);
                return false;
            }
            if (!ownsCurrentDocument(options.expectedRevisionToken)) {
                // The document that failed is gone. Toasting now would blame
                // whatever the user opened next, and the durable failure flag
                // would leave the status bar presenting a clean document as
                // unwritten for the rest of the session.
                BrowserLogger.debug('workspace', 'Dropped a save failure report for a replaced document', {
                    operationId,
                    reason,
                });
                return false;
            }
            return failureSurface.reportSaveFailure(
                operationId,
                reason,
                options.detail,
                options.failure,
                options.diagnostics,
                // The failure surface offers Save As where it can keep the changes elsewhere.
                () => {
                    if (ownsCurrentDocument()) {
                        void save({
                            kind: 'save-as',
                            optimizeLossless: deps.optimizePdfOnSaveAs?.value === true,
                        });
                    }
                },
                ...(isCandidateSave(request) ? [{persistFailure: false}] : []),
            );
        }

        /**
         * A dismissed Save As dialog is the one abort the user already knows
         * about. Everything else is matched to the document it belongs to: a
         * pre-write abort touched nothing, so the revision it planned against
         * must still be the open one; a post-write abort has already moved the
         * revision by design, leaving the paths as the only comparable identity.
         */
        function reportSaveAbort(result: TWorkspaceSaveAbort) {
            if (result.reason === 'cancelled') {
                return false;
            }
            // The Optimize dialog tells the reader the copy was saved without the tab switching to it.
            if (isCandidateSave(request) && result.failure?.externalWriteCommitted === true) {
                return false;
            }
            const outcome = extractSavePublicationOutcome(result.failure?.cause);
            const derivedExternalWriteCommitted = result.failure?.externalWriteCommitted ?? outcome?.externalWriteCommitted;
            const cleanMessage = outcome?.message ?? result.failure?.message;
            const diagnostics =
                result.failure === undefined
                    ? undefined
                    : derivedExternalWriteCommitted === undefined && outcome?.message === undefined
                      ? result.failure
                      : {
                            ...result.failure,
                            ...(cleanMessage === undefined ? {} : {message: cleanMessage}),
                            ...(derivedExternalWriteCommitted === undefined ? {} : {externalWriteCommitted: derivedExternalWriteCommitted}),
                            ...(derivedExternalWriteCommitted === true && result.failure.reason === 'write-failed'
                                ? {reason: 'refresh-failed' as const}
                                : {}),
                        };
            const detail =
                derivedExternalWriteCommitted === true && cleanMessage
                    ? cleanMessage
                    : derivedExternalWriteCommitted === null
                      ? cleanMessage && /may have been written/iu.test(cleanMessage)
                          ? cleanMessage
                          : `The file may have been written before an error interrupted confirmation${cleanMessage ? `: ${cleanMessage}` : '.'}`
                      : undefined;
            return reportSaveFailureIfCurrent(
                result.reason,
                result.origin.phase === 'pre-write'
                    ? {
                          expectedRevisionToken: result.origin.plannedRevisionToken,
                          ...(detail === undefined ? {} : {detail}),
                          ...(diagnostics === undefined ? {} : {diagnostics}),
                      }
                    : {
                          ...(detail === undefined ? {} : {detail}),
                          ...(diagnostics === undefined ? {} : {diagnostics}),
                      },
            );
        }

        function reportSaveError(error: unknown) {
            if (isAbortError(error)) {
                return false;
            }
            // The revision moved after this save captured it: a conflict,
            // told once. The user's edits stay unsaved for the next Save.
            if (isStaleRevisionError(error)) {
                return reportSaveFailureIfCurrent('document-changed');
            }
            const outcome = extractSavePublicationOutcome(error);
            const failure = isFailurePresentation(error)
                ? error
                : (getFailureReceipt(error) ??
                  BrowserLogger.error('workspace', 'Save failed', error, {code: 'RENDERER_WORKSPACE_OPERATION_FAILED'}));
            const rawDetail =
                outcome?.message ??
                (isFailurePresentation(error)
                    ? (error.description ?? getErrorMessage(error))
                    : (getDocumentMutationErrorPayload(error)?.message ?? getErrorMessage(error)));
            const detail =
                outcome?.externalWriteCommitted === null && !/may have been written/iu.test(rawDetail)
                    ? `The file may have been written before an error interrupted confirmation${rawDetail ? `: ${rawDetail}` : '.'}`
                    : rawDetail;
            return reportSaveFailureIfCurrent('unexpected-error', {
                detail,
                failure,
                // Its cause lets an engine limit be told as one.
                diagnostics: {
                    channel: 'save',
                    operation: 'persist',
                    phase: 'preflight',
                    reason: outcome?.externalWriteCommitted === true ? 'refresh-failed' : 'unknown',
                    message: rawDetail,
                    ...(outcome === null ? {} : {externalWriteCommitted: outcome.externalWriteCommitted}),
                    cause: error,
                },
            });
        }

        const runSave = async () => {
            if (!queuedTargetIsCurrent()) {
                BrowserLogger.debug('workspace', 'Dropped a queued save after its document lease became stale', {operationId});
                return false;
            }
            try {
                let plan: TWorkspaceSavePlan;
                let result: TInternalWorkspaceSaveExecutionResult;
                try {
                    // Nothing has been written yet, so the revision seen here
                    // still identifies the open document.
                    const revisionBeforeNotes = deps.document.revisionToken.value;
                    if (deps.annotations.openNoteCount.value > 0 && !(await deps.annotations.persistOpenNotes())) {
                        reportSaveFailureIfCurrent('note-persistence-failed', {
                            expectedRevisionToken: revisionBeforeNotes,
                            failure: deps.annotations.getNoteFailurePresentation?.(),
                        });
                        return false;
                    }

                    // A nonempty FreeText editor remains outside annotation
                    // storage until PDF.js commits it. Save planning must run
                    // after that commit, otherwise the toolbar can start a save
                    // whose captured dirty state still describes a clean file.
                    // It also joins a pending re-read, so dirty geometry is in the written page frame.
                    await deps.pdf.commitEditorsForSave?.({joinRead: true});
                    // A Save the app does not live to finish is rolled back at the next start; the drafts committed first
                    // hold its edits. A draft write that failed was told, and this Save's own commit holds them then.
                    await deps.lifecycle.commitDrafts('reported');

                    plan = createWorkspaceSavePlan({
                        request,
                        target: {
                            ...queuedTarget,
                            expectedRevisionToken: deps.document.revisionToken.value,
                        },
                        baseline: captureBaseline(deps),
                        dirtyState: collectDirtyState(deps),
                        hasManagedShapes: deps.shapes.hasManagedShapes(),
                        canPersistNativeWorkingCopy:
                            request.kind === 'repair'
                                ? Boolean(deps.persistence.repairWorkingCopy)
                                : request.kind === 'optimize'
                                  ? Boolean(deps.persistence.optimizeWorkingCopy)
                                  : false,
                    });

                    result =
                        (await unencryptedSaveNoticeGate(deps, plan, acknowledgedUnencryptedSaveSessions)) ??
                        (await executeSavePlan(plan, {
                            ...deps,
                            failureSurface,
                        }));
                    if (result.status !== 'saved') {
                        if (result.status === 'failed') {
                            reportSaveError(result.error);
                            return false;
                        }
                        reportSaveAbort(result);
                        return false;
                    }
                    // A Save in another owner's turn (Close, a switch) ends at its durable result; that owner decides what follows.
                    if (!holder && result.persisted.adoption) {
                        acceptance = deps.lifecycle.acceptAdoption?.(result.persisted.adoption);
                    }
                } catch (error) {
                    reportSaveError(error);
                    return false;
                }
                const committedPath = result.capturedWorkingPath ?? deps.document.workingCopyPath.value;
                const committedRevision = result.persisted.documentRevision?.token ?? result.capturedRevisionToken;
                const sameDocumentSession = () =>
                    deps.document.sessionKey.value === queuedTarget.expectedDocumentSessionKey &&
                    deps.document.workingCopyPath.value === committedPath;
                // The document still holds the revision this save committed.
                const holdsCommit = () =>
                    sameDocumentSession() && (!committedRevision || deps.document.revisionToken.value === committedRevision);
                const durableResultHeldBeforeReadBack = result.readBackDeferredCommitHeld === true && sameDocumentSession();
                if (holdsCommit()) {
                    completeSuccessfulSaveState(getCompletionBaseline(plan, result, deps), result.completion, deps);
                    // The PDF holds this Save, so settling its drafts never fails it; drafts it could not settle stay stale.
                    await deps.lifecycle
                        .commitDrafts('reported')
                        .catch((error: unknown) =>
                            BrowserLogger.warn('workspace', 'Drafts stay unsettled after a published Save', {error}),
                        );
                    if (!holdsCommit() && !durableResultHeldBeforeReadBack) {
                        return false;
                    }
                } else if (!durableResultHeldBeforeReadBack) {
                    return false;
                }
                if (result.persisted.outPath) {
                    deps.lifecycle.loadRecentFiles();
                }
                if (committedRevision) {
                    onCommitted?.(committedRevision);
                }
                if (isCandidateSave(request) && result.persisted.adoption) {
                    const adoptionOutcome = await result.persisted.adoption.catch(() => ({status: 'failed' as const}));
                    if (adoptionOutcome.status !== 'presented') {
                        return false;
                    }
                }
                saveSucceeded = true;
                return true;
            } finally {
                const durationMs = Math.round(nowMs() - startedAtMs);
                const log = durationMs >= SLOW_SAVE_TOTAL_WARN_MS ? BrowserLogger.warn : BrowserLogger.debug;
                log('workspace', 'Completed PDF save request', {
                    durationMs,
                    request: request.kind,
                    success: saveSucceeded,
                });
            }
        };
        // The command returns at its durable result; the lease and indicator last until its new revision's job ends.
        const durable = Promise.withResolvers<boolean>();
        void deps
            .runWithDocumentOperationLease(
                resolveOperationKind(request),
                async () => {
                    try {
                        durable.resolve(await runSave());
                        await acceptance;
                    } finally {
                        releaseIndicator();
                    }
                },
                holder,
            )
            .catch(durable.reject);
        return durable.promise;
    }

    // The document lease is the one queue. The target is captured when the
    // Save is requested and checked when the lease admits it. A Save the user
    // asks for while a job owns the document is refused here, before it queues;
    // one a lease holder runs is part of that holder's turn.
    function save(request: TWorkspaceSaveRequest, onCommitted?: TDocumentCommitReceipt, holder?: IDocumentOperationOwnership) {
        if (!holder && deps.isMutationLocked?.value === true) {
            return Promise.resolve(false);
        }
        return executeSave(
            request,
            {
                expectedDocumentSessionKey: deps.document.sessionKey.value,
                expectedOriginalPath: deps.document.originalPath.value,
                expectedWorkingPath: deps.document.workingCopyPath.value,
            },
            onCommitted,
            holder,
        );
    }

    const canSave = computed(
        () =>
            failureSurface.hasSaveFailure.value ||
            (deps.hasPendingUnsavedChanges?.value ??
                (deps.annotations.dirty.value ||
                    deps.annotations.hasChanges() ||
                    deps.metadata.pageLabelsDirty.value ||
                    deps.metadata.bookmarksDirty.value ||
                    deps.shapes.hasChanges())),
    );
    const saveIfDirty = (onCommitted?: TDocumentCommitReceipt, holder?: IDocumentOperationOwnership) =>
        deps.hasPendingUnsavedChanges && !canSave.value
            ? Promise.resolve(!failureSurface.hasSaveFailure.value)
            : save({kind: 'save'}, onCommitted, holder);

    // Every unsaved edit moves this on, also one undone again: an optimized
    // candidate made before it no longer holds what the reader sees.
    const editGeneration = shallowRef(0);
    watch(
        canSave,
        (dirty) => {
            if (dirty) {
                editGeneration.value += 1;
            }
        },
        {flush: 'sync'},
    );

    function revisionOptionsFor(token: TDocumentRevisionToken | null): IDocumentMutationRevisionOptions | undefined {
        return token === null ? undefined : {expectedDocumentRevisionToken: token};
    }

    /** The document is still the clean revision the candidate was made from. */
    function isOptimizedPdfCandidateCurrent(binding: IOptimizedPdfCandidateBinding) {
        return (
            deps.document.sessionKey.value === binding.sessionKey &&
            deps.document.workingCopyPath.value === binding.sessionPath &&
            deps.document.revisionToken.value === binding.revisionToken &&
            editGeneration.value === binding.editGeneration &&
            !canSave.value
        );
    }

    const OPTIMIZE_ENCRYPTED_REFUSAL_ERROR = 'Optimize PDF does not rewrite an encrypted PDF: it would no longer be one.';

    async function inspectPdfForOptimization(): Promise<IPdfOptimizeInspection | null> {
        const sessionKey = deps.document.sessionKey.value;
        const path = deps.document.workingCopyPath.value;
        const revisionToken = deps.document.revisionToken.value;
        const inspect = getDocumentFilesCapability().inspectPdfForOptimization;
        if (!path || !inspect) {
            return null;
        }
        if (deps.document.wasEncrypted?.value === true) {
            throw new Error(OPTIMIZE_ENCRYPTED_REFUSAL_ERROR);
        }
        const isStillSameRevision = () =>
            deps.document.sessionKey.value === sessionKey &&
            deps.document.workingCopyPath.value === path &&
            deps.document.revisionToken.value === revisionToken;
        try {
            const inspection = await inspect(path, revisionOptionsFor(revisionToken));
            return isStillSameRevision() ? inspection : null;
        } catch (error) {
            if (!isStillSameRevision()) {
                return null;
            }
            throw error;
        }
    }

    function discardOptimizedPdfCandidate(candidateId: string) {
        const discard = getDocumentFilesCapability().discardOptimizedPdfCandidate;
        void discard?.(candidateId).catch((error: unknown) =>
            BrowserLogger.warn('workspace', 'Failed to discard an optimized PDF candidate', {error}),
        );
    }

    const candidateRuns = new Map<TRequestId, AbortController>();

    /** Ends a candidate run: its flush stops short and the platform drops what it staged. */
    function cancelPdfOptimize(requestId: TRequestId) {
        const controller = candidateRuns.get(requestId);
        if (controller) {
            controller.abort();
            return;
        }
        void getDocumentFilesCapability()
            .cancelPdfOptimize?.(requestId)
            .catch((error: unknown) => BrowserLogger.warn('workspace', 'Failed to cancel a PDF optimization', {error}));
    }

    async function assertOptimizeEligibleBeforeFlush(path: TDocumentRef) {
        if (deps.document.wasEncrypted?.value === true) {
            throw new Error(OPTIMIZE_ENCRYPTED_REFUSAL_ERROR);
        }
        const analyze = getDocumentPdfCapability().analyzePdfConformance;
        if (typeof analyze !== 'function') {
            return;
        }
        const conformance = await analyze(path, {purpose: 'save-restrictions'});
        const skipReason = getPdfLosslessOptimizationSkipReason(conformance);
        if (skipReason) {
            throw new Error(`Optimize PDF does not rewrite a ${skipReason}: it would no longer be one.`);
        }
    }

    /**
     * Optimizes the document into a staged candidate. Unsaved edits are saved
     * first, in one lease turn that also captures the clean revision the
     * candidate is bound to; the run itself waits in no queue, and any edit,
     * save or document switch before it ends makes it stale.
     */
    async function prepareOptimizedPdfCandidate(
        options: IPdfOptimizeOptions,
        requestId: TRequestId,
    ): Promise<TOptimizedPdfCandidatePrepareOutcome> {
        const prepare = getDocumentFilesCapability().prepareOptimizedPdfCandidate;
        const sessionKey = deps.document.sessionKey.value;
        const requestedPath = deps.document.workingCopyPath.value;
        if (!prepare || !requestedPath) {
            return {status: 'unavailable'};
        }
        if (deps.document.wasEncrypted?.value === true) {
            throw new Error(OPTIMIZE_ENCRYPTED_REFUSAL_ERROR);
        }
        const controller = new AbortController();
        candidateRuns.set(requestId, controller);
        optimizeRequests.set(controller, null);
        try {
            const binding = await deps.runWithDocumentOperationLease('optimize-pdf', async (holder) => {
                if (deps.document.sessionKey.value !== sessionKey || deps.document.workingCopyPath.value !== requestedPath) {
                    return null;
                }
                if (canSave.value) {
                    await assertOptimizeEligibleBeforeFlush(requestedPath);
                    if (
                        controller.signal.aborted ||
                        deps.document.sessionKey.value !== sessionKey ||
                        deps.document.workingCopyPath.value !== requestedPath ||
                        !(await saveIfDirty(undefined, holder))
                    ) {
                        return null;
                    }
                }
                // A forced Save As may have moved the working copy.
                const sessionPath = deps.document.workingCopyPath.value;
                if (controller.signal.aborted || !sessionPath || canSave.value || deps.document.sessionKey.value !== sessionKey) {
                    return null;
                }
                return {
                    sessionKey,
                    sessionPath,
                    revisionToken: deps.document.revisionToken.value,
                    editGeneration: editGeneration.value,
                } satisfies IOptimizedPdfCandidateBinding;
            });
            if (!binding || controller.signal.aborted) {
                return controller.signal.aborted ? {status: 'cancelled'} : {status: 'stale'};
            }
            optimizeRequests.set(controller, binding.sessionPath);
            const cancelRun = () => {
                void getDocumentFilesCapability()
                    .cancelPdfOptimize?.(requestId)
                    .catch((error: unknown) => BrowserLogger.warn('workspace', 'Failed to cancel a PDF optimization', {error}));
            };
            controller.signal.addEventListener('abort', cancelRun, {once: true});
            let result: IPdfOptimizeCandidateResult;
            try {
                result = await prepare(binding.sessionPath, options, requestId, revisionOptionsFor(binding.revisionToken));
            } catch (error) {
                if (controller.signal.aborted || isAbortError(error)) {
                    return {status: 'cancelled'};
                }
                throw error;
            } finally {
                controller.signal.removeEventListener('abort', cancelRun);
            }
            if (result.outcome !== 'ready') {
                if (result.outcome === 'cancelled' || controller.signal.aborted) {
                    return {status: 'cancelled'};
                }
                if (!isOptimizedPdfCandidateCurrent(binding)) {
                    return {status: 'stale'};
                }
                return {status: 'declined', result};
            }
            const session: IOptimizedPdfCandidateSession = {...binding, candidate: result};
            if (controller.signal.aborted || !isOptimizedPdfCandidateCurrent(session)) {
                discardOptimizedPdfCandidate(result.candidateId);
                return controller.signal.aborted ? {status: 'cancelled'} : {status: 'stale'};
            }
            return {status: 'ready', session};
        } finally {
            candidateRuns.delete(requestId);
            optimizeRequests.delete(controller);
        }
    }

    const optimizeDraftSource = computed(() => {
        const sessionPath = deps.document.workingCopyPath.value;
        const revisionToken = deps.document.revisionToken.value;
        return sessionPath && revisionToken ? {sessionKey: deps.document.sessionKey.value, sessionPath, revisionToken} : null;
    });

    async function capturePdfOptimizeDraftSample(
        source: NonNullable<typeof optimizeDraftSource.value>,
        pageNumber: number,
        signal: AbortSignal,
    ) {
        const {capturePdfOptimizeDraftSample: capture, cancelPdfOptimizeDraftSample: cancel} = getDocumentFilesCapability();
        if (!capture || !cancel || signal.aborted) {
            return null;
        }
        const requestId = createRequestId('pdf-optimize-draft');
        const abortCapture = () => {
            void cancel(requestId).catch((error: unknown) => {
                BrowserLogger.warn('workspace', 'Failed to cancel an Optimize draft sample', {error});
            });
        };
        signal.addEventListener('abort', abortCapture, {once: true});
        try {
            return await capture(source.sessionPath, pageNumber, requestId, source.revisionToken);
        } finally {
            signal.removeEventListener('abort', abortCapture);
        }
    }

    function renderOptimizedPdfPreviewPair(session: IOptimizedPdfCandidateSession, pageNumber: number) {
        const render = getDocumentFilesCapability().renderOptimizedPdfPreviewPair;
        if (!render || !isOptimizedPdfCandidateCurrent(session)) {
            return Promise.resolve(null);
        }
        return render(session.sessionPath, session.candidate.candidateId, pageNumber);
    }

    /**
     * Saves a ready candidate as a copy and continues the document from it.
     * Call it synchronously from the Save Copy click: the browser's picker opens
     * before the first await. The candidate is checked against the document
     * before the picker, after it and right before it is written; a copy written
     * while an edit arrived stays on disk without the tab switching to it.
     */
    function saveOptimizedPdfCandidate(session: IOptimizedPdfCandidateSession): Promise<TOptimizedPdfCandidateSaveOutcome> {
        const candidateId = session.candidate.candidateId;
        if (savingCandidates.has(candidateId)) {
            return Promise.resolve({outcome: 'busy'});
        }
        if (!isOptimizedPdfCandidateCurrent(session)) {
            return Promise.resolve({outcome: 'stale'});
        }
        const files = getDocumentFilesCapability();
        const saveCandidate = files.saveOptimizedPdfCandidate;
        const nameFrom = deps.document.originalPath.value ?? session.sessionPath;
        const selection = files.prepareSaveOptimizedPdfCandidate?.(nameFrom);
        if (!selection && !saveCandidate) {
            return Promise.resolve({outcome: 'failed'});
        }
        savingCandidates.add(candidateId);
        return (async (): Promise<TOptimizedPdfCandidateSaveOutcome> => {
            try {
                const preparedSave = selection ? await selection : undefined;
                if (selection && !preparedSave) {
                    return {outcome: 'cancelled'};
                }
                if (!isOptimizedPdfCandidateCurrent(session)) {
                    return {outcome: 'stale'};
                }
                const write = preparedSave ?? saveCandidate;
                const attempt: {
                    written: IPdfOptimizeResult | null;
                    staleBeforeWrite: boolean;
                } = {
                    written: null,
                    staleBeforeWrite: false,
                };
                const writer: TPreparedPdfOptimizeCopy = async (path, _options, _requestId, revisionOptions) => {
                    if (path !== session.sessionPath || !isOptimizedPdfCandidateCurrent(session) || !write) {
                        attempt.staleBeforeWrite = true;
                        return {
                            ...pick(session.candidate, ['preset', 'originalBytes', 'optimizedBytes', 'optimizedPages', 'pageCount']),
                            outcome: 'cancelled',
                            path: null,
                            validation: null,
                        };
                    }
                    const written = await write(path, candidateId, revisionOptions);
                    attempt.written = written;
                    // Switching to the copy now would drop the edit that arrived meanwhile.
                    return written.outcome === 'saved' && !isOptimizedPdfCandidateCurrent(session) ? {...written, path: null} : written;
                };
                candidateWriters.add(writer);
                candidateAdoptionChecks.set(writer, () => isOptimizedPdfCandidateCurrent(session));
                const adopted = await save({
                    kind: 'optimize-copy',
                    options: {preset: session.candidate.preset},
                    preparedOptimize: writer,
                });
                const {written} = attempt;
                if (written?.outcome === 'saved' && written.path) {
                    return {
                        outcome: 'saved',
                        result: written,
                        adoptionFailed: !adopted,
                    };
                }
                if (attempt.staleBeforeWrite) {
                    return {outcome: 'stale'};
                }
                return written?.outcome === 'cancelled' ? {outcome: 'cancelled'} : {outcome: 'failed'};
            } finally {
                savingCandidates.delete(candidateId);
            }
        })();
    }

    return {
        save,
        hasSaveFailure: failureSurface.hasSaveFailure,
        canSave,
        isAnySaving: computed(() => deps.status.isSaving.value || deps.status.isSavingAs.value),
        handleSave: saveIfDirty,
        saveForExternalRead: saveIfDirty,
        getNativeSaveTransactionOptions: nativeSaveTransactionOptions,
        createPageMutationWriterSave: (options: Omit<Parameters<typeof createPageMutationWriterSave>[0], 'save'>) =>
            createPageMutationWriterSave({
                save: deps,
                ...options,
            }),
        handleSaveAs: (optimizeLossless = deps.optimizePdfOnSaveAs?.value === true) =>
            save({
                kind: 'save-as',
                optimizeLossless,
            }),
        handleRepairSave: save.bind(null, {kind: 'repair'}),
        handleOptimizePdfForInteraction: async (onCommitted?: TDocumentCommitReceipt) =>
            (!canSave.value || (await saveIfDirty())) && save({kind: 'optimize'}, onCommitted),
        optimizeCandidateEditGeneration: readonly(editGeneration),
        optimizeDraftSource,
        capturePdfOptimizeDraftSample,
        isOptimizedPdfCandidateCurrent,
        inspectPdfForOptimization,
        prepareOptimizedPdfCandidate,
        cancelPdfOptimize,
        discardOptimizedPdfCandidate,
        renderOptimizedPdfPreviewPair,
        saveOptimizedPdfCandidate,
        handleOptimizePdfAsCopy: (
            options: IPdfOptimizeOptions,
            requestId?: TRequestId,
            onResult?: (result: IPdfOptimizeResult) => void,
        ) => {
            if (deps.document.wasEncrypted?.value === true) {
                return Promise.reject(new Error(OPTIMIZE_ENCRYPTED_REFUSAL_ERROR));
            }
            // A platform that picks the copy's target itself opens its picker now,
            // before any await, so the click that submitted the dialog reaches it.
            const sessionPath = deps.document.workingCopyPath.value;
            const nameFrom = deps.document.originalPath.value ?? sessionPath;
            const selection = nameFrom ? getDocumentFilesCapability().prepareOptimizePdfAsCopy?.(nameFrom) : undefined;
            const controller = new AbortController();
            optimizeRequests.set(controller, null);
            return (async () => {
                try {
                    const preparedOptimize = selection ? await selection : undefined;
                    // A canceled picker, a workspace that went away or another
                    // document that took over saves nothing.
                    if (
                        (selection && !preparedOptimize) ||
                        controller.signal.aborted ||
                        deps.document.workingCopyPath.value !== sessionPath
                    ) {
                        return false;
                    }
                    // The Save before the copy and the copy are one turn of the picked document: the dialog closes at their durable results.
                    return await deps.runWithDocumentOperationLease('optimize-pdf', async (holder) => {
                        if (
                            deps.document.workingCopyPath.value !== sessionPath ||
                            (canSave.value && !(await saveIfDirty(undefined, holder))) ||
                            controller.signal.aborted
                        ) {
                            return false;
                        }
                        optimizeRequests.set(controller, deps.document.workingCopyPath.value);
                        return save(
                            {
                                kind: 'optimize-copy',
                                options,
                                ...(requestId === undefined ? {} : {requestId}),
                                ...(onResult === undefined ? {} : {onResult}),
                                ...(preparedOptimize
                                    ? {
                                          preparedOptimize,
                                          signal: controller.signal,
                                      }
                                    : {}),
                            },
                            undefined,
                            holder,
                        );
                    });
                } finally {
                    optimizeRequests.delete(controller);
                }
            })();
        },
    };
};
