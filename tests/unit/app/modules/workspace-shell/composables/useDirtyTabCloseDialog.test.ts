import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { effectScope, nextTick, shallowRef, triggerRef } from 'vue';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { useDirtyTabCloseDialog } from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';
import {
    createWorkspaceDocumentController,
    type IWorkspaceDocumentController,
} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentInstanceId } from '@contracts/documentInstanceId';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({ t: (key: string) => key }),
}));

const scopes: Array<ReturnType<typeof effectScope>> = [];

function createDirtyTab(id: string, fileName: string, documentInstanceId: string, folder = '/documents') {
    return createWorkspaceDocumentController({
        tabId: id,
        assignment: {
            fileName,
            originalPath: requireDocumentRef(`${folder}/${fileName}`),
            documentInstanceId: requireDocumentInstanceId(documentInstanceId),
            isDirty: true,
            isDjvu: false,
        },
    });
}

function createHarness(
    initialTabs: IWorkspaceDocumentController[],
    getDirtyCloseKind?: Parameters<typeof useDirtyTabCloseDialog>[0]['getDirtyCloseKind'],
) {
    const sessions = shallowRef(new Map(initialTabs.map((session) => [[...session.views.value.keys()][0]!, session])));
    const scope = effectScope();
    scopes.push(scope);
    const dialog = scope.run(() =>
        useDirtyTabCloseDialog({
            getSession: (tabId) => sessions.value.get(tabId) ?? null,
            ...(getDirtyCloseKind ? { getDirtyCloseKind } : {}),
        }),
    )!;
    return {
        dialog,
        removeTab(tabId: string) {
            sessions.value.delete(tabId);
            triggerRef(sessions);
        },
    };
}

afterEach(() => {
    for (const scope of scopes.splice(0)) {
        scope.stop();
    }
});

describe('useDirtyTabCloseDialog', () => {
    it('saves a whiteboard without asking, and still asks for an ordinary PDF of the same name', async () => {
        const whiteboardName = 'Whiteboard 2026-12-20 21.15.pdf';
        const { dialog } = createHarness([
            createDirtyTab('whiteboard', whiteboardName, 'generation-1', '/data/Whiteboards'),
            createDirtyTab('copy', whiteboardName, 'generation-2', '/documents'),
        ]);

        await expect(dialog.requestDirtyTabCloseConfirmation('whiteboard')).resolves.toBe('save');
        expect(dialog.dirtyTabCloseDialogOpen.value).toBe(false);

        const copy = dialog.requestDirtyTabCloseConfirmation('copy');
        expect(dialog.dirtyTabCloseDialogOpen.value).toBe(true);
        dialog.resolveDirtyTabCloseDialog('cancel');
        await expect(copy).resolves.toBe('cancel');
    });

    it('names the document and resolves with the chosen decision', async () => {
        const { dialog } = createHarness([createDirtyTab('tab-1', 'a.pdf', 'generation-1')]);

        const discard = dialog.requestDirtyTabCloseConfirmation('tab-1');
        expect(dialog.dirtyTabCloseDialogOpen.value).toBe(true);
        expect(dialog.dirtyTabCloseTargetName.value).toBe('a.pdf');
        dialog.resolveDirtyTabCloseDialog('discard');
        await expect(discard).resolves.toBe('discard');
        expect(dialog.dirtyTabCloseDialogOpen.value).toBe(false);

        const save = dialog.requestDirtyTabCloseConfirmation('tab-1');
        dialog.resolveDirtyTabCloseDialog('save');
        await expect(save).resolves.toBe('save');
    });

    it('dismisses when the tab now holds another document', async () => {
        const target = createDirtyTab('target', 'Large Lexicon.pdf', 'generation-1');
        const other = createDirtyTab('other', 'Other.pdf', 'generation-1');
        const { dialog } = createHarness([target, other]);

        const confirmation = dialog.requestDirtyTabCloseConfirmation('target');
        target.assign({
            fileName: 'Replacement.pdf',
            originalPath: requireDocumentRef('/documents/Replacement.pdf'),
            documentInstanceId: requireDocumentInstanceId('generation-2'),
            isDirty: true,
            isDjvu: false,
        });
        await nextTick();

        expect(dialog.dirtyTabCloseDialogOpen.value).toBe(false);
        await expect(confirmation).resolves.toBe('cancel');
        expect(other.snapshot.value.dirty).toBe(true);
    });

    it('omits Save for review-only tabs and asks even for whiteboards with review drafts', async () => {
        const whiteboardName = 'Whiteboard 2026-12-20 21.15.pdf';
        const { dialog } = createHarness(
            [
                createDirtyTab('review-only', 'scan.pdf', 'generation-1'),
                createDirtyTab('whiteboard', whiteboardName, 'generation-2', '/data/Whiteboards'),
            ],
            () => ({ canSave: false, hasReviewDrafts: true }),
        );

        const reviewClose = dialog.requestDirtyTabCloseConfirmation('review-only');
        expect(dialog.dirtyTabCloseDialogOpen.value).toBe(true);
        expect(dialog.dirtyTabCloseCanSave.value).toBe(false);
        expect(dialog.dirtyTabCloseHasReviewDrafts.value).toBe(true);
        dialog.resolveDirtyTabCloseDialog('discard');
        await expect(reviewClose).resolves.toBe('discard');

        const whiteboardClose = dialog.requestDirtyTabCloseConfirmation('whiteboard');
        expect(dialog.dirtyTabCloseDialogOpen.value).toBe(true);
        expect(dialog.dirtyTabCloseCanSave.value).toBe(false);
        expect(dialog.dirtyTabCloseHasReviewDrafts.value).toBe(true);
        dialog.resolveDirtyTabCloseDialog('cancel');
        await expect(whiteboardClose).resolves.toBe('cancel');
    });
});
