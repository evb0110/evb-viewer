import { beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, ref } from 'vue';
import { requireDocumentRef } from '@contracts/documentRef';
import type { TPdfSource } from '@app/types/pdfUi';
import type { TDirtyCloseDecision } from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';
import { usePageFileOperations } from '@app/modules/workspace-shell/composables/usePageFileOperations';
import { createWorkspaceDocumentController } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';

const toastAddMock = vi.fn();

beforeEach(() => {
    toastAddMock.mockReset();
    vi.stubGlobal('useTypedI18n', () => ({ t: (key: string) => key }));
    vi.stubGlobal('useToast', () => ({ add: toastAddMock, remove: vi.fn() }));
});

function createHarness(options: { hasSaveable: boolean; hasReviewDrafts: boolean; decisions: TDirtyCloseDecision[] }) {
    const hasSaveable = ref(options.hasSaveable);
    const hasReviewDrafts = ref(options.hasReviewDrafts);
    const decisions = [...options.decisions];
    const requestDirtyTabCloseConfirmation = vi.fn(async (): Promise<TDirtyCloseDecision> => decisions.shift() ?? 'cancel');
    const handleSave = vi.fn(async () => {
        hasSaveable.value = false;
        return true;
    });
    const closeFile = vi.fn();
    const controller = createWorkspaceDocumentController({ tabId: 'tab-1' });
    const ops = usePageFileOperations({
        tabId: 'tab-1',
        requestDirtyTabCloseConfirmation,
        pdfSrc: ref<TPdfSource | null>({ kind: 'path', path: requireDocumentRef('browser://documents/a.pdf'), size: 100 }),
        hasDocument: ref(true),
        isAnySaving: ref(false),
        isHistoryBusy: ref(false),
        isExportingDocx: ref(false),
        isAnyAnnotationNoteSaving: ref(false),
        annotationNoteWindows: ref([]),
        hasSaveableUnsavedChanges: computed(() => hasSaveable.value),
        hasPendingUnsavedChanges: computed(() => hasSaveable.value || hasReviewDrafts.value),
        annotationDirty: ref(false),
        isDirty: hasSaveable,
        pageLabelsDirty: ref(false),
        bookmarksDirty: ref(false),
        persistAllAnnotationNotes: vi.fn(async () => true),
        handleSave,
        runWithDocumentOperationLease: controller.operationLease.runExclusive,
        pickFileToOpen: vi.fn(async () => null),
        openFile: vi.fn(async () => ({ status: 'cancelled' as const })),
        openFileDirect: vi.fn(async () => ({ status: 'cancelled' as const })),
        openFileDirectBatch: vi.fn(async () => ({ status: 'cancelled' as const })),
        closeFile,
        closeAllDropdowns: vi.fn(),
        emitOpenInNewTab: vi.fn(),
        runDocumentOpen: vi.fn(async () => false),
    });
    return { ops, hasSaveable, hasReviewDrafts, requestDirtyTabCloseConfirmation, handleSave, closeFile };
}

describe('usePageFileOperations close with unapplied Text Review drafts', () => {
    it('saves PDF edits then asks before discarding remaining review drafts without showing a save error', async () => {
        const harness = createHarness({
            hasSaveable: true,
            hasReviewDrafts: true,
            decisions: ['cancel'],
        });

        await expect(harness.ops.handleCloseFileFromUi({ persist: true })).resolves.toBe(false);
        expect(harness.handleSave).toHaveBeenCalledTimes(1);
        expect(harness.hasSaveable.value).toBe(false);
        expect(harness.requestDirtyTabCloseConfirmation).toHaveBeenCalledTimes(1);
        expect(harness.closeFile).not.toHaveBeenCalled();
        expect(toastAddMock).not.toHaveBeenCalled();
    });

    it('closes after saving PDF edits when the reader confirms discarding remaining review drafts', async () => {
        const harness = createHarness({
            hasSaveable: true,
            hasReviewDrafts: true,
            decisions: ['discard'],
        });

        await expect(harness.ops.handleCloseFileFromUi({ persist: true })).resolves.toBe(true);
        expect(harness.handleSave).toHaveBeenCalledTimes(1);
        expect(harness.requestDirtyTabCloseConfirmation).toHaveBeenCalledTimes(1);
        expect(harness.closeFile).toHaveBeenCalledTimes(1);
        expect(toastAddMock).not.toHaveBeenCalled();
    });

    it('never loops or calls handleSave when persist close arrives with only review drafts open', async () => {
        const harness = createHarness({
            hasSaveable: false,
            hasReviewDrafts: true,
            decisions: ['save'],
        });

        await expect(harness.ops.handleCloseFileFromUi({ persist: true })).resolves.toBe(false);
        expect(harness.handleSave).not.toHaveBeenCalled();
        expect(harness.requestDirtyTabCloseConfirmation).toHaveBeenCalledTimes(1);
        expect(harness.closeFile).not.toHaveBeenCalled();
        expect(toastAddMock).not.toHaveBeenCalled();
    });
});
