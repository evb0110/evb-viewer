import type { IDocumentTextCatalogPage } from '@contracts/documentTextCatalog';
import { createPageIdentityDeltaPageMapper, type IPageIdentityDelta } from '@contracts/electronApiPageOps';
import { requirePageNumber } from '@contracts/pageNumbers';
import { reviewedPage, createReviewLayout, type IReviewParagraph } from '@app/utils/textReview';

const MAX_DELETED_DRAFT_CHECKPOINTS = 32;

interface IReviewChange {
    index: number;
    text: string;
    direction: IReviewParagraph['direction'];
}
function change(paragraph: IReviewParagraph): IReviewChange {
    return { index: paragraph.id, text: paragraph.text, direction: paragraph.direction };
}
function isDirty(paragraphs: readonly IReviewParagraph[]) {
    return paragraphs.some((p) => p.text !== p.source || p.direction !== 'auto');
}
export function useTextReview(documentKey: Readonly<Ref<string | null>>) {
    const drafts = shallowReactive(new Map<string, ReturnType<typeof createDraft>>());
    const deleted = new Map<string, Map<string, number>>();
    const pageMapVersion = ref(0);
    watch(
        documentKey,
        () => {
            drafts.clear();
            deleted.clear();
            pageMapVersion.value += 1;
        },
        { flush: 'sync' },
    );
    const hasDirtyDrafts = computed(() => {
        void pageMapVersion.value;
        return Array.from(drafts.values()).some((draft) => draft.pageNumber !== null && isDirty(draft.paragraphs));
    });
    const retained = (pageNumber: number, currentDigest: string | null) => {
        void pageMapVersion.value;
        return (
            Array.from(drafts.values()).find(
                (draft) => draft.pageNumber === pageNumber && draft.contentDigest !== currentDigest && isDirty(draft.paragraphs),
            ) ?? null
        );
    };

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
            pageNumber: page.pageNumber as number | null,
            contentDigest: page.contentDigest,
            paragraphs,
            regions,
            undo,
            redo,
            edit(paragraph: IReviewParagraph, text: string, direction = paragraph.direction) {
                if (draft.pageNumber === null || retained(draft.pageNumber, draft.contentDigest)) {
                    return;
                }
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
        retained,
        discardRetained: (contentDigest: string) => drafts.delete(contentDigest),
        mapPageIdentity(delta: IPageIdentityDelta, checkpoint?: string) {
            const restored = checkpoint ? deleted.get(checkpoint) : undefined;
            if (checkpoint && restored) {
                deleted.delete(checkpoint);
            }
            const mapPage = createPageIdentityDeltaPageMapper(delta);
            const dropped = new Map<string, number>();
            for (const [digest, draft] of drafts) {
                if (draft.pageNumber === null) {
                    continue;
                }
                const nextPage = mapPage(requirePageNumber(draft.pageNumber));
                if (nextPage === null) {
                    dropped.set(digest, draft.pageNumber);
                    draft.pageNumber = null;
                } else {
                    draft.pageNumber = nextPage;
                }
            }
            if (restored) {
                for (const [digest, oldPage] of restored) {
                    const draft = drafts.get(digest);
                    if (draft && draft.pageNumber === null) {
                        draft.pageNumber = oldPage;
                    }
                }
            }
            if (checkpoint && dropped.size > 0) {
                deleted.set(checkpoint, dropped);
                while (deleted.size > MAX_DELETED_DRAFT_CHECKPOINTS) {
                    const oldest = deleted.keys().next().value;
                    if (oldest !== undefined) {
                        deleted.delete(oldest);
                    }
                }
            }
            pageMapVersion.value += 1;
        },
        draft(page: IDocumentTextCatalogPage) {
            const current = drafts.get(page.contentDigest) ?? createDraft(page);
            current.pageNumber = page.pageNumber;
            return current;
        },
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
            const pages = new Map(
                Array.from(drafts)
                    .filter(([, draft]) => draft.pageNumber !== null)
                    .map(([key, draft]) => [key, draft.paragraphs.map((p) => ({ ...p }))]),
            );
            return (page: IDocumentTextCatalogPage) => {
                const paragraphs = pages.get(page.contentDigest);
                return paragraphs && isDirty(paragraphs) ? reviewedPage(page, paragraphs) : page;
            };
        },
    };
}
