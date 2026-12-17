import type { IReviewParagraph } from '@app/utils/textReview';

// A text layer may be replaced on zoom. Rebuild only the transient range
// against EVB text spans, without mutating them or interfering with selection and search.
export function useReviewHighlight(
    host: () => HTMLElement | null,
    page: Readonly<Ref<number>>,
    paragraphs: () => IReviewParagraph[] | undefined,
    selected: Readonly<Ref<number | null>>,
) {
    watch(
        [host, page, paragraphs, selected],
        ([root, number, items, index], _, cleanup) => {
            if (!root || index === null) {
                return;
            }
            const source = items?.[index]?.source;
            if (!source || typeof Highlight === 'undefined') {
                return;
            }
            const preceding = items?.slice(0, index) ?? [];
            const name = 'review-paragraph';
            const highlight = CSS.highlights.get(name) ?? new Highlight();
            let range: Range | undefined;
            const clean = (text: string) => text.replace(/[\s\p{Cf}]/gu, '');
            const needle = clean(source);
            if (!needle) {
                return;
            }
            function update() {
                if (range) {
                    highlight.delete(range);
                }
                const layer = root?.querySelector(`.page_container[data-page="${number}"] .text-layer`);
                if (!layer) {
                    return;
                }
                const walker = document.createTreeWalker(layer, NodeFilter.SHOW_TEXT);
                const nodes: Array<{ node: Node; start: number; end: number }> = [];
                let text = '';
                for (let node = walker.nextNode(); node; node = walker.nextNode()) {
                    const start = text.length;
                    text += clean(node.textContent ?? '');
                    if (text.length > start) {
                        nodes.push({ node, start, end: text.length });
                    }
                }
                let from = 0;
                for (const previous of preceding) {
                    const segment = clean(previous.source);
                    const position = text.indexOf(segment, from);
                    if (position >= 0) {
                        from = position + segment.length;
                    }
                }
                const offset = text.indexOf(needle, from) >= 0 ? text.indexOf(needle, from) : text.indexOf(needle);
                if (offset < 0) {
                    return;
                }
                const start = nodes.find((entry) => entry.end > offset);
                const end = nodes.find((entry) => entry.end >= offset + needle.length);
                if (!start || !end) {
                    return;
                }
                range = new Range();
                range.setStartBefore(start.node);
                range.setEndAfter(end.node);
                highlight.add(range);
                CSS.highlights.set(name, highlight);
            }
            const observer = new MutationObserver(update);
            observer.observe(root, { subtree: true, childList: true });
            update();
            cleanup(() => {
                observer.disconnect();
                if (range) {
                    highlight.delete(range);
                }
                if (!highlight.size) {
                    CSS.highlights.delete(name);
                }
            });
        },
        { flush: 'post', immediate: true },
    );
}
