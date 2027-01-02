import { describe, expect, it } from 'vitest';
import { ref } from 'vue';
import type { IDocumentTextCatalogPage } from '@contracts/documentTextCatalog';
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
});
