import { describe, expect, it, vi } from 'vitest';
import { effectScope, nextTick, ref, shallowRef } from 'vue';
import type { IPdfDocument } from '@app/types/pdfDocument';
import { normalizePdfOpeningPage, useOpeningPageState } from '@app/modules/pdf-viewer/runtime/composables/pdf/useOpeningPageState';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';

function createFakePdfDocument(numPages: number): IPdfDocument {
    return {
        numPages,
        loadingTask: { destroy: async () => {} },
        getPage: async () => {
            throw new Error('not used');
        },
        getPageLabels: async () => null,
        getDestination: async () => null,
        getPageIndex: async () => 0,
        cleanup: async () => {},
    };
}

describe('useOpeningPageState', () => {
    it('normalizes default page 1 and null to null and rejects out-of-range values', () => {
        expect(normalizePdfOpeningPage(null, 10)).toBeNull();
        expect(normalizePdfOpeningPage(1, 10)).toBeNull();
        expect(normalizePdfOpeningPage(2, 10)).toBe(2);
        expect(normalizePdfOpeningPage(10, 10)).toBe(10);
        expect(normalizePdfOpeningPage(0, 10)).toBeUndefined();
        expect(normalizePdfOpeningPage(11, 10)).toBeUndefined();
        expect(normalizePdfOpeningPage(2.5, 10)).toBeUndefined();
    });

    it('reads opening page from the document, tracks edits, and reconciles save/recovery', async () => {
        const scope = effectScope();
        const pdfDocument = shallowRef<IPdfDocument | null>(createFakePdfDocument(5));
        const totalPages = ref(5);
        const workingCopyPath = ref(requireDocumentRef('/tmp/book.pdf'));
        const documentRevisionToken = ref(requireDocumentRevisionToken('rev-1'));
        const readOpeningPage = vi.fn(async () => 2);
        const onOpeningPageDirty = vi.fn();
        const onOpeningPageSaved = vi.fn();

        const state = scope.run(() =>
            useOpeningPageState({
                pdfDocument,
                totalPages,
                markDirty: () => {},
                workingCopyPath,
                documentRevisionToken,
                readOpeningPage,
                onOpeningPageDirty,
                onOpeningPageSaved,
            }),
        )!;

        await state.whenOpeningPageSettled();
        await nextTick();

        expect(readOpeningPage).toHaveBeenCalledTimes(1);
        expect(state.openingPage.value).toBe(2);
        expect(state.openingPageDirty.value).toBe(false);
        expect(state.openingPageResolved.value).toBe(true);

        // No-op update to same value does not dirty.
        expect(state.handleOpeningPageUpdate(2)).toBe(false);
        expect(state.openingPageDirty.value).toBe(false);

        // Changing to page 3 dirties and notifies.
        expect(state.handleOpeningPageUpdate(3)).toBe(true);
        expect(state.openingPage.value).toBe(3);
        expect(state.openingPageDirty.value).toBe(true);
        expect(onOpeningPageDirty).toHaveBeenCalledTimes(1);

        const recovery = state.captureRecovery();
        expect(recovery).toMatchObject({
            dirty: true,
            page: 3,
        });

        // Saving written value 3 clears dirty; editing while saving keeps dirty if written differs.
        state.markOpeningPageSaved(3);
        expect(state.openingPageDirty.value).toBe(false);
        expect(onOpeningPageSaved).toHaveBeenCalledWith(3);

        // Setting page 1 normalizes to null (default).
        expect(state.handleOpeningPageUpdate(1)).toBe(true);
        expect(state.openingPage.value).toBeNull();
        expect(state.openingPageDirty.value).toBe(true);

        // Restoring recovery puts back page 3 as dirty.
        state.restoreRecovery(recovery!);
        expect(state.openingPage.value).toBe(3);
        expect(state.openingPageDirty.value).toBe(true);

        scope.stop();
    });
});
