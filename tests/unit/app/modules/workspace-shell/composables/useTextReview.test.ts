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
});
