import type { IDocumentTextCatalogPage } from '@contracts/documentTextCatalog';
import { reviewedPage, createReviewLayout, type IReviewParagraph } from '@app/utils/textReview';

interface IReviewChange {
    index: number;
    text: string;
    direction: IReviewParagraph['direction'];
}
function change(paragraph: IReviewParagraph): IReviewChange {
    return { index: paragraph.id, text: paragraph.text, direction: paragraph.direction };
}
export function useTextReview(documentKey: Readonly<Ref<string | null>>) {
    const drafts = shallowReactive(new Map<string, ReturnType<typeof createDraft>>());
    watch(documentKey, () => drafts.clear(), { flush: 'sync' });
    const hasDirtyDrafts = computed(() => {
        for (const draft of drafts.values()) {
            if (draft.paragraphs.some((p) => p.text !== p.source || p.direction !== 'auto')) {
                return true;
            }
        }
        return false;
    });

    function createDraft(page: IDocumentTextCatalogPage) {
        const { paragraphs, regions } = reactive(createReviewLayout(page));
        const undo = reactive<IReviewChange[]>([]);
        const redo = reactive<IReviewChange[]>([]);
        function set(next: IReviewChange, stack = undo) {
            const paragraph = paragraphs[next.index]!;
            if (next.text === paragraph.text && next.direction === paragraph.direction) {
                return;
            }
            stack.push(change(paragraph));
            if (stack.length > 100) {
                stack.shift();
            }
            paragraph.text = next.text;
            paragraph.direction = next.direction;
        }
        const draft = {
            paragraphs,
            regions,
            undo,
            redo,
            edit(paragraph: IReviewParagraph, text: string, direction = paragraph.direction) {
                drafts.set(page.contentDigest, draft);
                set({ index: paragraph.id, text, direction });
                redo.length = 0;
            },
            move(back: boolean) {
                const next = (back ? undo : redo).pop();
                if (next) {
                    set(next, back ? redo : undo);
                }
            },
        };
        return draft;
    }
    return {
        hasDirtyDrafts,
        draft: (page: IDocumentTextCatalogPage) => drafts.get(page.contentDigest) ?? createDraft(page),
        committed(page: IDocumentTextCatalogPage, updated: IDocumentTextCatalogPage | null) {
            // Undoing the PDF mutation must show the original text again.
            const previous = drafts.get(page.contentDigest);
            drafts.delete(page.contentDigest);
            if (updated?.pageNumber !== page.pageNumber || !previous?.paragraphs.some((p) => p.direction !== 'auto')) {
                return;
            }
            // Direction is an export preference. Carry it across a word correction
            // only when the reloaded paragraph still matches the edited text.
            const next = createDraft(updated);
            for (const paragraph of next.paragraphs) {
                const edited = previous.paragraphs[paragraph.id];
                if (edited?.text === paragraph.source) {
                    paragraph.direction = edited.direction;
                }
            }
            drafts.set(updated.contentDigest, next);
        },
        snapshot() {
            const pages = new Map(Array.from(drafts, ([key, draft]) => [key, draft.paragraphs.map((p) => ({ ...p }))]));
            return (page: IDocumentTextCatalogPage) => {
                const paragraphs = pages.get(page.contentDigest);
                return paragraphs?.some((p) => p.text !== p.source || p.direction !== 'auto') ? reviewedPage(page, paragraphs) : page;
            };
        },
    };
}
