import type {IAnnotationCreationFailureReport} from '@app/modules/pdf-viewer/public';
import type {TTranslateFn} from '@i18n-app';
import type {IPdfPersistFailure} from '@app/types/pdfUi';
import {NATIVE_ERROR_ENVELOPE_SCHEMA} from '@contracts/nativeErrors';
import {findSerializableErrorEnvelope} from '@contracts/serializableError';
import {getFailureReceipt, type FailureReceipt} from '@contracts/diagnostics/failureReceipt';
import {BrowserLogger} from '@app/utils/browserLogger';
import {getErrorMessage} from '@app/utils/error';
import {isPdfjsAssetVersionMismatch} from '@app/modules/workspace-shell/composables/isPdfjsAssetVersionMismatch';
import {
    classifyDocumentOpenError,
    describeBrowserEngineLimit,
} from '@app/modules/workspace-shell/composables/document-session/classifyDocumentOpenError';
import type {IPdfValidationResult} from '@contracts/pdfConformance';
import {BROWSER_QPDF_MAX_INPUT_BYTES} from '@contracts/browserQpdfEngine';
import {
    isFailurePresentation,
    copyTextToClipboard,
    getNonEmptyDetails,
    useFailureToast,
    type IFailurePresentation,
} from '@app/composables/useFailureToast';

/**
 * One place where workspace operations that failed become visible.
 *
 * Before issue #91 each site invented its own reporting, so several failure
 * paths reported nothing at all. Callers hand this surface a typed reason; it
 * owns the localized copy and the toast. An open's failure is told by the
 * tab's document session instead.
 *
 * Saves keep durable status; rejected note drafts retain their presentation
 * in the existing note owner so Retry and Save preserve the same receipt.
 */
type TWorkspaceFailureDomain = 'save' | 'annotation';

// Another program holds the file, or its folder cannot be written: Save As can still keep the changes elsewhere.
const HELD_OR_DENIED_MESSAGE = /EACCES|EPERM|EBUSY|permission denied|access (?:is )?denied|os error (?:5|13)/iu;

export type TWorkspaceSaveFailureReason =
    | 'validation-rejected'
    | 'note-persistence-failed'
    | 'capability-unavailable'
    | 'native-save-required'
    | 'too-large-for-edit'
    | 'persist-rejected'
    | 'document-changed'
    | 'working-copy-missing'
    | 'unexpected-error';

/**
 * How a document that failed to open or render is described, without telling
 * anyone: the localized reason, the failure's one receipt and its raw cause
 * for Copy details. The document session presents it once.
 */
export function describeDocumentOpenFailure(error: unknown, t: TTranslateFn): IFailurePresentation & {description: string} {
    const technicalDetails = getErrorMessage(error).trim();
    return {
        failure:
            getFailureReceipt(error) ??
            BrowserLogger.error('workspace', 'Document failed to open', error, {code: 'RENDERER_PDF_DOCUMENT_LOAD_FAILED'}),
        title: t('errors.file.open'),
        description: isPdfjsAssetVersionMismatch(technicalDetails)
            ? t('errors.file.pdfjsAssetMismatch')
            : classifyDocumentOpenError(error, null, t),
        ...(technicalDetails ? {technicalDetails} : {}),
    };
}

export const useWorkspaceFailureSurface = () => {
    const {t} = useTypedI18n();
    const toast = useToast();
    const {presentFailureToast} = useFailureToast();
    const saveFailurePresentation = shallowRef<IFailurePresentation | null>(null);

    // Only the operation reported last per domain, so a long session of failed
    // attempts cannot accumulate ids nothing will ever read again.
    const lastReportedOperationIds = new Map<TWorkspaceFailureDomain, string>();

    function clearSaveFailure() {
        lastReportedOperationIds.delete('save');
        saveFailurePresentation.value = null;
    }

    function describeSaveFailure(reason: TWorkspaceSaveFailureReason, persistence?: IPdfPersistFailure) {
        const engineLimit = persistence?.cause === undefined ? null : describeBrowserEngineLimit(persistence.cause, t);
        if (engineLimit) {
            return engineLimit;
        }
        if (persistence?.reason === 'original-changed') {
            return persistence.keptFilePath
                ? t('errors.file.originalSavedOtherKept', {path: persistence.keptFilePath})
                : t('errors.save.originalChanged');
        }
        if (persistence?.reason === 'source-unavailable') {
            return t('errors.save.openedVersionUnavailable');
        }
        const message = persistence?.message ?? '';
        if (HELD_OR_DENIED_MESSAGE.test(message)) {
            return t(
                /EBUSY/iu.test(message)
                    ? 'errors.save.fileBusy'
                    : /The PDF is read-only or locked/u.test(message)
                      ? 'errors.save.fileReadOnly'
                      : 'errors.save.permissionDenied',
            );
        }
        if (/The original file cannot be read:/u.test(message)) {
            return t('errors.save.originalUnreadable');
        }
        if (/ENOSPC|EDQUOT|no space left|not enough space|disk (?:is )?full|os error (?:28|112)/iu.test(message)) {
            return t('errors.save.diskFull');
        }
        const identityLimit =
            persistence?.channel === 'native'
                ? /(?:\.(?:stableKey|annotationId|id)|\.deleted(?:AnnotationIds|StableKeys)\[\d+\]) must (?:contain at most|be a string with at most) (\d+) UTF-8 bytes/u.exec(
                      message,
                  )?.[1]
                : undefined;
        if (identityLimit) {
            return t('errors.save.annotationIdentityTooLong', {limit: identityLimit});
        }
        const nativeError = findSerializableErrorEnvelope(persistence?.cause, NATIVE_ERROR_ENVELOPE_SCHEMA);
        if (nativeError?.code === 'corrupt-xref' || nativeError?.code === 'invalid-request') {
            return t('errors.save.validation');
        }
        if (persistence?.channel === 'native' && reason !== 'validation-rejected') {
            return t(nativeError?.code === 'io' ? 'errors.save.writeFailed' : 'errors.save.nativeFailure');
        }
        const messages: Partial<Record<TWorkspaceSaveFailureReason, string>> = {
            'validation-rejected': t('errors.save.validation'),
            'note-persistence-failed': t('errors.save.openNotes'),
            'document-changed': t('errors.save.documentChanged'),
            'too-large-for-edit': t('errors.save.tooLargeForEdit'),
            'working-copy-missing': t('errors.save.workingCopyMissing'),
        };
        return messages[reason] ?? t('errors.save.notCompleted');
    }

    function reportSaveFailure(
        operationId: string,
        reason: TWorkspaceSaveFailureReason,
        detail?: string | null,
        existingReceipt?: FailureReceipt | IFailurePresentation,
        diagnostics?: IPdfPersistFailure,
        saveAs?: () => void,
        options?: {persistFailure?: boolean},
    ) {
        if (lastReportedOperationIds.get('save') === operationId) {
            return false;
        }
        const priorPresentation = isFailurePresentation(existingReceipt) ? existingReceipt : undefined;
        // These say what happened better than any raw detail.
        const toldByReason = diagnostics?.cause !== undefined && describeBrowserEngineLimit(diagnostics.cause, t) !== null;
        const description = toldByReason
            ? describeSaveFailure(reason, diagnostics)
            : (detail ?? priorPresentation?.description ?? describeSaveFailure(reason, diagnostics));
        const receipt =
            priorPresentation?.failure ??
            (isFailurePresentation(existingReceipt) ? undefined : existingReceipt) ??
            getFailureReceipt(diagnostics?.cause) ??
            BrowserLogger.error(
                'workspace',
                'Workspace save failed',
                {
                    operationId,
                    reason,
                    detail: description,
                    ...(diagnostics === undefined ? {} : {diagnostics}),
                },
                {code: 'RENDERER_WORKSPACE_OPERATION_FAILED'},
            );
        const presentation: IFailurePresentation = {
            ...priorPresentation,
            failure: receipt,
            title: t('errors.file.save'),
            description,
            ...(saveAs && (diagnostics?.reason === 'original-changed' || HELD_OR_DENIED_MESSAGE.test(diagnostics?.message ?? ''))
                ? {
                      actions: [
                          {
                              label: t('toolbar.saveAs'),
                              onClick: saveAs,
                          },
                      ],
                  }
                : {}),
            ...(diagnostics
                ? {
                      technicalDetails: getNonEmptyDetails([
                          diagnostics.message,
                          diagnostics.validation?.errors.join('\n'),
                          diagnostics.cause === undefined ? undefined : getErrorMessage(diagnostics.cause),
                      ]),
                  }
                : {}),
        };
        lastReportedOperationIds.set('save', operationId);
        // A lost target is told once; a copy failure leaves the source clean; only a failure of the current document is kept.
        if (options?.persistFailure !== false) {
            saveFailurePresentation.value = reason === 'document-changed' ? null : presentation;
        }
        presentFailureToast(presentation);
        return true;
    }

    /**
     * Not every rejected creation deserves a toast. Markup shortcuts fire on
     * every pointer release, and an annotation whose editor is still resolving
     * is not a user problem, so those reasons return without a toast.
     * A visible reason can carry no extra detail beyond the shared title;
     * its existing operation and receipt still own the feedback.
     */
    function reportAnnotationFailure(failure: IAnnotationCreationFailureReport) {
        if (
            failure.reason === 'no-selection' ||
            failure.reason === 'selection-not-in-text-layer' ||
            failure.reason === 'editor-unavailable'
        ) {
            BrowserLogger.debug('annotations', 'Annotation creation failure is not user-visible', failure);
            return false;
        }
        const description = failure.reason === 'selection-spans-pages' ? t('errors.annotation.selectionSpansPages') : undefined;
        if (lastReportedOperationIds.get('annotation') === failure.operationId) {
            return false;
        }
        lastReportedOperationIds.set('annotation', failure.operationId);
        if (failure.kind === 'expected') {
            BrowserLogger.warn('annotations', 'Annotation creation ended with an expected outcome', failure.outcome);
            toast.add({
                color: 'warning',
                title: t('errors.annotation.create'),
                ...(description ? {description} : {}),
            });
            return true;
        }
        presentFailureToast({
            failure: failure.failure,
            title: t('errors.annotation.create'),
            ...(description ? {description} : {}),
        });
        return true;
    }

    function reportNoteFailure(input: {
        cause?: unknown;
        message?: string;
        retry?: () => void;
        previous?: IFailurePresentation;
    }): IFailurePresentation {
        const reason =
            (input.cause === undefined ? (input.message ?? '') : getErrorMessage(input.cause)).trim() ||
            t('errors.annotation.noteUpdateRejected');
        const presentation: IFailurePresentation = {
            failure:
                getFailureReceipt(input.cause) ??
                input.previous?.failure ??
                BrowserLogger.error('annotations', 'Annotation note operation failed', input.cause ?? reason, {
                    code: 'RENDERER_WORKSPACE_OPERATION_FAILED',
                }),
            title: (input.message ?? '').trim() || t('errors.annotation.updateNote'),
            description: t('errors.annotation.noteDraftRetained', {reason}),
            technicalDetails: reason,
            ...(input.retry
                ? {
                      actions: [
                          {
                              label: t('common.retry'),
                              onClick: input.retry,
                          },
                      ],
                  }
                : {}),
        };
        presentFailureToast(presentation);
        return presentation;
    }

    /** A failed load's description, with the repair command when PDF.js assets do not match. */
    function describeOpenFailure(error: unknown) {
        const presentation = describeDocumentOpenFailure(error, t);
        if (!isPdfjsAssetVersionMismatch(presentation.technicalDetails ?? '')) {
            return presentation;
        }
        return {
            ...presentation,
            actions: [
                {
                    label: t('errors.file.pdfjsAssetRepairAction'),
                    onClick: () => {
                        void copyTextToClipboard('pnpm install --frozen-lockfile').then((copied) =>
                            toast.add({
                                color: copied ? 'success' : 'error',
                                title: t(copied ? 'errors.file.pdfjsAssetRepairCopied' : 'errors.file.pdfjsAssetRepairCopyFailed'),
                            }),
                        );
                    },
                },
            ],
        };
    }

    /**
     * A save the browser could check only for loadability goes ahead; a
     * warning says so, without marking the save failed.
     */
    function reportSaveValidationLimitation(validation: IPdfValidationResult) {
        if (!validation.isValid || validation.tool !== 'browser' || validation.warnings.length === 0) {
            return;
        }
        toast.add({
            color: 'warning',
            title: t('errors.browser.validationLimitedTitle'),
            description: t('errors.browser.validationLimited', {limitMiB: Math.round(BROWSER_QPDF_MAX_INPUT_BYTES / (1024 * 1024))}),
        });
    }

    return {
        hasSaveFailure: computed(() => saveFailurePresentation.value !== null),
        saveFailurePresentation,
        getLastFailurePresentation: () => saveFailurePresentation.value,
        clearSaveFailure,
        reportSaveFailure,
        reportSaveValidationLimitation,
        reportFailure: presentFailureToast,
        reportAnnotationFailure,
        reportNoteFailure,
        describeOpenFailure,
    };
};

export type TWorkspaceFailureSurface = ReturnType<typeof useWorkspaceFailureSurface>;
