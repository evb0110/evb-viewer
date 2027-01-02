import { describe, expect, it } from 'vitest';
import { ref } from 'vue';
import type { IDocumentTextCatalogPage } from '@contracts/documentTextCatalog';
import { invertPageIdentityDelta, type IPageIdentityDelta } from '@contracts/electronApiPageOps';
import { requirePageNumber } from '@contracts/pageNumbers';
import { useTextReview } from '@app/modules/workspace-shell/composables/useTextReview';

function createCatalogPage(overrides: Partial<IDocumentTextCatalogPage> = {}): IDocumentTextCatalogPage {
    return {
        pageNumber: requirePageNumber(1),
        text: 'Original paragraph text',
        source: 'pdf-native',
        contentDigest: 'digest-1',
        ...overrides,
    };
}

describe('useTextReview', () => {
    it('tracks dirty drafts across edit, undo, direction change, commit, and document identity reset', () => {
        const documentKey = ref<string | null>('doc-1');
        const review = useTextReview(documentKey);
        const page = createCatalogPage();

        expect(review.hasDirtyDrafts.value).toBe(false);

        const draft = review.draft(page);
        expect(review.hasDirtyDrafts.value).toBe(false);

        draft.edit(draft.paragraphs[0]!, 'Corrected text');
        expect(review.hasDirtyDrafts.value).toBe(true);

        // Undo back to the source text clears the dirty flag.
        draft.move(true);
        expect(review.hasDirtyDrafts.value).toBe(false);

        // Redo restores the dirty flag.
        draft.move(false);
        expect(review.hasDirtyDrafts.value).toBe(true);

        // Committing the page removes the unapplied draft.
        review.committed(page, createCatalogPage({ text: 'Corrected text', contentDigest: 'digest-2' }));
        expect(review.hasDirtyDrafts.value).toBe(false);

        // Direction-only changes are also tracked as unapplied drafts and clear only when document identity changes.
        const secondPage = createCatalogPage({ text: 'Corrected text', contentDigest: 'digest-2' });
        const secondDraft = review.draft(secondPage);
        secondDraft.edit(secondDraft.paragraphs[0]!, 'Corrected text', 'rtl');
        expect(review.hasDirtyDrafts.value).toBe(true);

        // Same document identity keeps drafts (e.g. across Save As working-copy path swaps).
        documentKey.value = 'doc-1';
        expect(review.hasDirtyDrafts.value).toBe(true);

        // Opening another document or closing clears drafts.
        documentKey.value = 'doc-2';
        expect(review.hasDirtyDrafts.value).toBe(false);
    });

    it('retains an earlier dirty draft when page text changes after OCR until discarded', () => {
        const documentKey = ref<string | null>('doc-1');
        const review = useTextReview(documentKey);
        const beforeOcr = createCatalogPage({ pageNumber: requirePageNumber(1), text: 'Old OCR text', contentDigest: 'digest-old' });
        const afterOcr = createCatalogPage({ pageNumber: requirePageNumber(1), text: 'Fresh OCR text', contentDigest: 'digest-new' });

        const oldDraft = review.draft(beforeOcr);
        oldDraft.edit(oldDraft.paragraphs[0]!, 'User corrected text');
        expect(review.hasDirtyDrafts.value).toBe(true);
        expect(review.retained(1, beforeOcr.contentDigest)).toBeNull();

        // After OCR replaces the page text with a new digest, the old draft stays reachable as retained.
        const retained = review.retained(1, afterOcr.contentDigest);
        expect(retained?.contentDigest).toBe('digest-old');
        expect(retained?.paragraphs[0]?.text).toBe('User corrected text');
        expect(review.retained(1, null)?.contentDigest).toBe('digest-old');
        expect(review.hasDirtyDrafts.value).toBe(true);

        // Snapshot must not overwrite the new page text with the stale retained draft.
        expect(review.snapshot()(afterOcr).text).toBe('Fresh OCR text');

        // Editing the new text is blocked while the retained draft has not been discarded.
        const newDraft = review.draft(afterOcr);
        newDraft.edit(newDraft.paragraphs[0]!, 'Should stay blocked');
        expect(newDraft.paragraphs[0]?.text).toBe('Fresh OCR text');

        // Discarding the retained draft clears dirty state and unlocks editing on the new text.
        review.discardRetained(retained!.contentDigest);
        expect(review.retained(1, afterOcr.contentDigest)).toBeNull();
        expect(review.hasDirtyDrafts.value).toBe(false);

        newDraft.edit(newDraft.paragraphs[0]!, 'Edited fresh text');
        expect(newDraft.paragraphs[0]?.text).toBe('Edited fresh text');
        expect(review.hasDirtyDrafts.value).toBe(true);
    });

    it('does not retain a reverted clean draft after OCR', () => {
        const documentKey = ref<string | null>('doc-1');
        const review = useTextReview(documentKey);
        const beforeOcr = createCatalogPage({ pageNumber: requirePageNumber(1), text: 'Old OCR text', contentDigest: 'digest-old' });
        const afterOcr = createCatalogPage({ pageNumber: requirePageNumber(1), text: 'Fresh OCR text', contentDigest: 'digest-new' });

        const oldDraft = review.draft(beforeOcr);
        oldDraft.edit(oldDraft.paragraphs[0]!, 'Temporary edit');
        oldDraft.move(true);

        expect(review.hasDirtyDrafts.value).toBe(false);
        expect(review.retained(1, afterOcr.contentDigest)).toBeNull();
    });

    it('remaps draft page numbers across earlier page deletions so neighbors are not blocked', () => {
        const documentKey = ref<string | null>('doc-1');
        const review = useTextReview(documentKey);
        const page5 = createCatalogPage({ pageNumber: requirePageNumber(5), text: 'Page five text', contentDigest: 'digest-5' });
        const page6 = createCatalogPage({ pageNumber: requirePageNumber(6), text: 'Page six text', contentDigest: 'digest-6' });

        const draft5 = review.draft(page5);
        draft5.edit(draft5.paragraphs[0]!, 'Corrected page five');

        // Delete page 2 of a 6-page document: old page 5 becomes 4, old page 6 becomes 5.
        const deletePage2: IPageIdentityDelta = {
            previousPageCount: 6,
            nextPageCount: 5,
            ranges: [
                { kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 1 },
                { kind: 'delete', fromPageNumber: 2, count: 1 },
                { kind: 'move', fromPageNumber: 3, toPageNumber: 2, count: 4 },
            ],
        };
        review.mapPageIdentity(deletePage2, 'cmd-delete-2');

        // The corrected page is now 4: no false retained banner, and its correction moved with it.
        expect(review.retained(4, 'digest-5')).toBeNull();
        expect(review.draft({ ...page5, pageNumber: requirePageNumber(4) }).paragraphs[0]?.text).toBe('Corrected page five');

        // The new page 5 (formerly page 6) must NOT inherit old page 5's draft as retained and remains editable.
        expect(review.retained(5, 'digest-6')).toBeNull();
        const newPage5Draft = review.draft({ ...page6, pageNumber: requirePageNumber(5) });
        newPage5Draft.edit(newPage5Draft.paragraphs[0]!, 'Edited page six');
        expect(newPage5Draft.paragraphs[0]?.text).toBe('Edited page six');
    });

    it('drops a deleted page draft from active state and restores it on undo', () => {
        const documentKey = ref<string | null>('doc-1');
        const review = useTextReview(documentKey);
        const page2 = createCatalogPage({ pageNumber: requirePageNumber(2), text: 'Page two text', contentDigest: 'digest-2' });
        const page3 = createCatalogPage({ pageNumber: requirePageNumber(3), text: 'Page three text', contentDigest: 'digest-3' });

        const draft2 = review.draft(page2);
        draft2.edit(draft2.paragraphs[0]!, 'Corrected page two');
        expect(review.hasDirtyDrafts.value).toBe(true);

        const deletePage2: IPageIdentityDelta = {
            previousPageCount: 3,
            nextPageCount: 2,
            ranges: [
                { kind: 'retain', fromPageNumber: 1, toPageNumber: 1, count: 1 },
                { kind: 'delete', fromPageNumber: 2, count: 1 },
                { kind: 'move', fromPageNumber: 3, toPageNumber: 2, count: 1 },
            ],
        };
        review.mapPageIdentity(deletePage2, 'cmd-delete-2');

        // Neighboring page 3 (now page 2) must not inherit the deleted page's draft, and dirty clears.
        expect(review.retained(2, page3.contentDigest)).toBeNull();
        expect(review.hasDirtyDrafts.value).toBe(false);
        expect(review.snapshot()(page2).text).toBe('Page two text');

        // Undoing the delete restores page 2's draft and unsaved state immediately.
        review.mapPageIdentity(invertPageIdentityDelta(deletePage2), 'cmd-delete-2');
        expect(review.hasDirtyDrafts.value).toBe(true);
        expect(review.draft(page2).paragraphs[0]?.text).toBe('Corrected page two');
        expect(review.retained(2, 'digest-other-after-ocr')?.contentDigest).toBe('digest-2');
    });
});
