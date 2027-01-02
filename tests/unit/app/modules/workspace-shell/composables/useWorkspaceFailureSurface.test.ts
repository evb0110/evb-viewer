import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IAnnotationCreationFailureReport } from '@app/modules/pdf-viewer/public/viewerTypes';
import { BrowserLogger } from '@app/utils/browserLogger';
import { SerializableError } from '@contracts/serializableError';
import { formatFailurePresentationCopy } from '@app/composables/useFailureToast';
import { toastDescriptionContaining } from '@tests/helpers/toastDescription';
import type { IPdfNativeSaveResult, TDocumentSaveResult } from '@contracts/electronApiDocuments';

const toastAddMock = vi.fn();
vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
vi.stubGlobal('useToast', () => ({ add: toastAddMock }));

const { useWorkspaceFailureSurface } = await import('@app/modules/workspace-shell/composables/useWorkspaceFailureSurface');

function expectedAnnotationReport(
    operationId: string,
    reason: Extract<IAnnotationCreationFailureReport, { kind: 'expected' }>['reason'],
): IAnnotationCreationFailureReport {
    return {
        kind: 'expected',
        operationId,
        pageNumber: requirePageNumber(1),
        reason,
        outcome: {
            kind: 'expected',
            code:
                reason === 'selection-spans-pages' || reason === 'no-selection' || reason === 'selection-not-in-text-layer'
                    ? 'validation-rejected'
                    : 'temporarily-unavailable',
        },
    };
}

// The composable resolves both globals on every call, so the stubs have to
// outlive each test and are dropped once for the file.
afterAll(() => {
    vi.unstubAllGlobals();
});

describe('useWorkspaceFailureSurface', () => {
    beforeEach(() => {
        toastAddMock.mockClear();
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('keeps the note cause, receipt and retry when Save encounters the same rejected draft', () => {
        const surface = useWorkspaceFailureSurface();
        const retry = vi.fn();
        const note = surface.reportNoteFailure({
            cause: new Error('Document policy refused the note'),
            retry,
        });
        expect(formatFailurePresentationCopy(note)).toContain('Document policy refused the note');
        expect(note.actions?.[0]?.label).toBe('common.retry');

        surface.reportSaveFailure('save-with-rejected-note', 'note-persistence-failed', undefined, note);
        const saved = surface.saveFailurePresentation.value;
        expect(saved?.failure).toBe(note.failure);
        expect(saved?.description).toBe(note.description);
        expect(saved && formatFailurePresentationCopy(saved)).toContain('Document policy refused the note');
        saved?.actions?.[0]?.onClick();
        expect(retry).toHaveBeenCalledOnce();
        expect(new Set(toastAddMock.mock.calls.map(([toast]) => toast.id)).size).toBe(1);
    });

    it('shows one toast when a low-level failure and a service result share an operation', () => {
        const surface = useWorkspaceFailureSurface();

        expect(surface.reportSaveFailure('save-1', 'validation-rejected')).toBe(true);
        expect(surface.reportSaveFailure('save-1', 'persist-rejected')).toBe(false);

        expect(toastAddMock).toHaveBeenCalledOnce();
        expect(toastAddMock).toHaveBeenCalledWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.file.save',
                description: toastDescriptionContaining('errors.save.validation'),
            }),
        );
        expect(surface.hasSaveFailure.value).toBe(true);
    });

    it('drops the durable state when the save domain is cleared', () => {
        const surface = useWorkspaceFailureSurface();

        surface.reportSaveFailure('save-1', 'persist-rejected');
        expect(surface.hasSaveFailure.value).toBe(true);

        surface.clearSaveFailure();

        expect(surface.hasSaveFailure.value).toBe(false);
    });

    it('tells the user about a superseded save without keeping it against the next document', () => {
        const surface = useWorkspaceFailureSurface();

        expect(surface.reportSaveFailure('save-1', 'document-changed')).toBe(true);

        expect(toastAddMock).toHaveBeenCalledWith(
            expect.objectContaining({ description: toastDescriptionContaining('errors.save.documentChanged') }),
        );
        expect(surface.hasSaveFailure.value).toBe(false);
    });

    it.each([
        ['EACCES: permission denied', 'errors.save.permissionDenied'],
        ['EBUSY: resource busy or locked, rename source.pdf -> source.pdf.bak', 'errors.save.fileBusy'],
        ['The original file cannot be read: ENOENT: no such file or directory', 'errors.save.originalUnreadable'],
        ['The original file cannot be read: EBUSY: resource busy or locked', 'errors.save.fileBusy'],
        ['The original file cannot be read: EACCES: permission denied', 'errors.save.permissionDenied'],
    ])('keeps the native bridge receipt and cause for %s in the save presentation', (message, description) => {
        const receipt = {
            code: 'UNCLASSIFIED_RENDERER_ERROR',
            eventId: '0123456789abcdef0123456789abcdef',
            occurredAt: 1,
            severity: 'error',
        } as IFailureReceipt;
        const cause = Object.assign(new Error(message), { failure: receipt });
        const surface = useWorkspaceFailureSurface();
        surface.reportSaveFailure('save-native', 'persist-rejected', undefined, undefined, {
            channel: 'native',
            operation: 'persist',
            phase: 'mutation',
            reason: 'write-failed',
            message: cause.message,
            cause,
        });
        expect(surface.saveFailurePresentation.value).toMatchObject({
            failure: receipt,
            description,
            technicalDetails: expect.stringContaining(cause.message),
        });
        expect(toastAddMock).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: receipt.eventId }));
    });

    it.each(['structured', 'native'] as const)('names a changed original from the decoded %s save result and offers Save As', (channel) => {
        const result: TDocumentSaveResult | IPdfNativeSaveResult =
            channel === 'structured'
                ? {
                      ok: false,
                      reason: 'original-changed',
                      externalWriteCommitted: false,
                  }
                : {
                      applied: false,
                      reason: 'original-changed',
                      validation: null,
                  };
        if (!('reason' in result) || !result.reason) {
            throw new Error('The save refusal lost its reason');
        }
        const surface = useWorkspaceFailureSurface();
        let destination = '';
        surface.reportSaveFailure(
            'changed-original',
            'persist-rejected',
            undefined,
            undefined,
            {
                channel,
                operation: 'persist',
                phase: 'publish-original',
                reason: result.reason,
            },
            () => {
                destination = 'saved-as.pdf';
            },
        );

        expect(surface.saveFailurePresentation.value?.description).toBe('errors.save.originalChanged');
        const toast = toastAddMock.mock.calls[0]?.[0];
        expect(toast.actions.map((action: { label: string }) => action.label)).toEqual(['toolbar.saveAs', 'errors.runtime.copy']);
        toast.actions[0].onClick();
        expect(destination).toBe('saved-as.pdf');
        expect(surface.hasSaveFailure.value).toBe(true);
    });

    it.each(['structured', 'native'] as const)(
        'identifies a retained revision without misnaming it after a late %s conflict',
        (channel) => {
            const keptFilePath = '/documents/report (original).pdf';
            const message = `The original changed elsewhere. A version was kept at ${keptFilePath}.`;
            const result: TDocumentSaveResult | IPdfNativeSaveResult =
                channel === 'structured'
                    ? {
                          ok: false,
                          reason: 'original-changed',
                          externalWriteCommitted: true,
                          keptFilePath,
                          message,
                      }
                    : {
                          applied: false,
                          reason: 'original-changed',
                          validation: null,
                          keptFilePath,
                      };
            if (!('reason' in result) || !result.reason || !('keptFilePath' in result)) {
                throw new Error('The late conflict lost its kept path');
            }
            const surface = useWorkspaceFailureSurface();
            let destination = '';
            surface.reportSaveFailure(
                'late-original-change',
                'persist-rejected',
                undefined,
                undefined,
                {
                    channel,
                    operation: 'persist',
                    phase: 'publish-original',
                    reason: result.reason,
                    keptFilePath: result.keptFilePath,
                    message,
                },
                () => {
                    destination = 'saved-as.pdf';
                },
            );

            const description = `errors.file.originalSavedOtherKept:${JSON.stringify({ path: keptFilePath })}`;
            expect(surface.saveFailurePresentation.value?.description).toBe(description);
            const toast = toastAddMock.mock.calls[0]?.[0];
            expect(toast.description).toEqual(toastDescriptionContaining(description));
            expect(toast.actions.map((action: { label: string }) => action.label)).toEqual(['toolbar.saveAs', 'errors.runtime.copy']);
            toast.actions[0].onClick();
            expect(destination).toBe('saved-as.pdf');
            expect(formatFailurePresentationCopy(surface.saveFailurePresentation.value!)).toContain(keptFilePath);
        },
    );

    it('names a PDF whose opened bytes are gone from the decoded native refusal, without a Save As that would meet it again', () => {
        const result: IPdfNativeSaveResult = {
            applied: false,
            reason: 'source-unavailable',
            validation: null,
            error: { code: 'native-failure', message: 'The document as it was opened is no longer available' },
        };
        if (!result.reason) {
            throw new Error('The save refusal lost its reason');
        }
        const surface = useWorkspaceFailureSurface();
        surface.reportSaveFailure(
            'opened-version-gone',
            'persist-rejected',
            undefined,
            undefined,
            {
                channel: 'native',
                operation: 'persist',
                phase: 'mutation',
                reason: result.reason,
                ...(result.error ? { message: result.error.message, cause: result.error } : {}),
            },
            () => undefined,
        );

        expect(surface.saveFailurePresentation.value?.description).toBe('errors.save.openedVersionUnavailable');
        const toast = toastAddMock.mock.calls[0]?.[0];
        expect(toast.actions.map((action: { label: string }) => action.label)).toEqual(['errors.runtime.copy']);
    });

    it('keeps a genuine write failure separate from a changed original', () => {
        const surface = useWorkspaceFailureSurface();
        surface.reportSaveFailure('write-failed', 'persist-rejected', undefined, undefined, {
            channel: 'file:saveStructured',
            operation: 'persist',
            phase: 'publish-original',
            reason: 'write-failed',
        });
        expect(surface.saveFailurePresentation.value?.description).toBe('errors.save.notCompleted');
        expect(toastAddMock.mock.calls[0]?.[0].actions.map((action: { label: string }) => action.label)).toEqual(['errors.runtime.copy']);
    });

    it('keeps a rejected annotation out of the save state', () => {
        const surface = useWorkspaceFailureSurface();

        expect(surface.reportAnnotationFailure(expectedAnnotationReport('annotation-create-1', 'selection-spans-pages'))).toBe(true);

        expect(toastAddMock).toHaveBeenCalledWith(
            expect.objectContaining({
                color: 'warning',
                title: 'errors.annotation.create',
                description: 'errors.annotation.selectionSpansPages',
            }),
        );
        expect(surface.hasSaveFailure.value).toBe(false);
    });

    it('stays silent for annotation reasons that are ordinary no-ops', () => {
        const surface = useWorkspaceFailureSurface();

        expect(surface.reportAnnotationFailure(expectedAnnotationReport('annotation-create-1', 'no-selection'))).toBe(false);
        expect(surface.reportAnnotationFailure(expectedAnnotationReport('annotation-create-2', 'editor-unavailable'))).toBe(false);
        expect(surface.reportAnnotationFailure(expectedAnnotationReport('annotation-create-3', 'selection-not-in-text-layer'))).toBe(false);

        expect(toastAddMock).not.toHaveBeenCalled();
    });

    it('presents the bridge-owned receipt for an annotation defect', () => {
        const receipt = {
            code: 'UNCLASSIFIED_RENDERER_ERROR',
            eventId: 'annotation-failure-123456789',
            occurredAt: 1,
            severity: 'error',
        } as IFailureReceipt;
        const capture = vi.spyOn(BrowserLogger, 'error');
        const surface = useWorkspaceFailureSurface();

        expect(
            surface.reportAnnotationFailure({
                kind: 'fault',
                operationId: 'annotation-create-1',
                pageNumber: requirePageNumber(1),
                reason: 'mode-switch-failed',
                failure: receipt,
            }),
        ).toBe(true);

        expect(capture).not.toHaveBeenCalled();
        expect(toastAddMock).toHaveBeenCalledWith(
            expect.objectContaining({
                color: 'error',
                title: 'errors.annotation.create',
                description: toastDescriptionContaining('errors.runtime.errorId: annotati'),
            }),
        );
    });

    it.each([
        [
            'structured save with direct QuotaExceededError cause',
            'persist-rejected' as const,
            undefined,
            'The quota has been exceeded.',
            new DOMException('The quota has been exceeded.', 'QuotaExceededError'),
        ],
        [
            'save-as raw detail with wrapped QuotaExceededError cause',
            'unexpected-error' as const,
            'The quota has been exceeded.',
            'The quota has been exceeded.',
            new Error('wrapped', { cause: new DOMException('The quota has been exceeded.', 'QuotaExceededError') }),
        ],
    ])('reports browser storage full copy for %s', (_label, reason, detail, message, cause) => {
        const surface = useWorkspaceFailureSurface();
        surface.reportSaveFailure(`storage-full-${reason}`, reason, detail, undefined, {
            channel: 'save',
            operation: 'persist',
            phase: 'publish-original',
            reason: 'write-failed',
            message,
            cause,
        });

        expect(surface.saveFailurePresentation.value?.description).toBe('errors.browser.storageFull');
    });

    it.each([
        ['structured save', 'persist-rejected' as const, undefined],
        ['save error with raw detail', 'unexpected-error' as const, 'The original file cannot be read: NotFoundError'],
    ])('offers Save As when the original file is gone (%s)', (_label, reason, detail) => {
        const surface = useWorkspaceFailureSurface();
        const saveAs = vi.fn();
        surface.reportSaveFailure(
            `missing-original-${reason}`,
            reason,
            detail,
            undefined,
            {
                channel: 'file:saveStructured',
                operation: 'saveFileStructured',
                phase: 'publish-original',
                reason: 'write-failed',
                message: 'The original file cannot be read: NotFoundError',
            },
            saveAs,
        );

        expect(surface.saveFailurePresentation.value?.description).toBe('errors.save.originalUnreadable');
        const toast = toastAddMock.mock.calls[0]?.[0];
        expect(toast.actions.map((action: { label: string }) => action.label)).toEqual(['toolbar.saveAs', 'errors.runtime.copy']);
        toast.actions[0].onClick();
        expect(saveAs).toHaveBeenCalledOnce();
    });
});

describe('useWorkspaceFailureSurface describing a failed open', () => {
    beforeEach(() => {
        toastAddMock.mockClear();
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('explains a too-large DjVu page and keeps its receipt and cause, without a toast', () => {
        const receipt = {
            code: 'RENDERER_DJVU_OPERATION_FAILED',
            eventId: 'd'.repeat(32),
            occurredAt: 1,
            severity: 'error',
        } as IFailureReceipt;
        const capture = vi.spyOn(BrowserLogger, 'error');
        const error = Object.assign(
            new SerializableError({
                code: 'djvu-raster-limit',
                message: 'DjVu page 1 (10000x8001) exceeds the browser full-resolution raster budget',
            }),
            { failure: receipt },
        );

        expect(useWorkspaceFailureSurface().describeOpenFailure(error)).toEqual({
            failure: receipt,
            title: 'errors.file.open',
            description: 'errors.file.djvuRasterLimit',
            technicalDetails: 'DjVu page 1 (10000x8001) exceeds the browser full-resolution raster budget',
        });
        expect(capture).not.toHaveBeenCalled();
        expect(toastAddMock).not.toHaveBeenCalled();
    });

    it('keeps native tool output out of the explanation of an unexplained failure', () => {
        const presentation = useWorkspaceFailureSurface().describeOpenFailure(
            new Error('djvused failed with exit code 1 (DjVuDocEditor.cpp:178)'),
        );

        expect(presentation.description).toBe('errors.file.openDescription');
        expect(presentation.technicalDetails).toBe('djvused failed with exit code 1 (DjVuDocEditor.cpp:178)');
        expect(presentation.failure.code).toBe('RENDERER_PDF_DOCUMENT_LOAD_FAILED');
    });
});
